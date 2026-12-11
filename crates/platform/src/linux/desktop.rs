//! Default applications, as the desktops pick them: a file's MIME type by the globs of the shared
//! MIME database, the application associated with the type in `mimeapps.list`, and that
//! application's `Exec` line expanded for the file (the Desktop Entry Specification, and
//! "Associations Between MIME Types and Applications"). Nothing goes through a shell: the
//! program is started with its arguments, one each, as they are read here.

use std::collections::HashSet;
use std::ffi::{OsStr, OsString};
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::linux::ini::{Group, Ini};

/// The folders the desktop's specifications look in, the user's own first.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Dirs {
    /// Those with a `mimeapps.list`: `$XDG_CONFIG_HOME` (`~/.config`), then each of
    /// `$XDG_CONFIG_DIRS` (`/etc/xdg`).
    pub config: Vec<PathBuf>,
    /// Those with an `applications` folder (the `.desktop` entries) and a `mime` folder (the
    /// globs): `$XDG_DATA_HOME` (`~/.local/share`), then each of `$XDG_DATA_DIRS`
    /// (`/usr/local/share`, `/usr/share`).
    pub data: Vec<PathBuf>,
}

impl Dirs {
    /// From the environment, as a program the desktop started sees it. A variable that is unset
    /// or empty has the specification's default (XDG Base Directory Specification).
    pub fn from_env() -> Self {
        let home = std::env::var_os("HOME").map(PathBuf::from);
        let many = |variable: &str, default: &[&str]| -> Vec<PathBuf> {
            match std::env::var_os(variable).filter(|value| !value.is_empty()) {
                Some(value) => std::env::split_paths(&value).collect(),
                None => default.iter().map(PathBuf::from).collect(),
            }
        };
        let one = |variable: &str, default: &str| {
            std::env::var_os(variable)
                .filter(|value| !value.is_empty())
                .map(PathBuf::from)
                .or_else(|| home.clone().map(|home| home.join(default)))
                .into_iter()
                .collect::<Vec<_>>()
        };
        let (mut config, mut data) = (Vec::new(), Vec::new());
        config.extend(one("XDG_CONFIG_HOME", ".config"));
        config.extend(many("XDG_CONFIG_DIRS", &["/etc/xdg"]));
        data.extend(one("XDG_DATA_HOME", ".local/share"));
        data.extend(many("XDG_DATA_DIRS", &["/usr/local/share", "/usr/share"]));
        Self { config, data }
    }
}

/// An application, as its desktop entry names it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Application {
    /// Its id: the name of its desktop entry (`org.gnome.gedit.desktop`).
    pub id: String,
    /// Its name for the user (`Text Editor`): the entry's `Name` in the user's language.
    pub name: String,
    /// The entry itself.
    pub file: PathBuf,
    /// The entry's main group, for its `Exec` line.
    entry: Group,
    /// The locale `name` was read in; the other translated values are read in it too.
    locale: String,
}

/// A chooser row. Being listed as an installed application does not make it a handler.
#[derive(Debug)]
pub struct AppCandidate {
    /// The entry whose command opens the selected file.
    pub app: Application,
    /// Associated with the requested type (including its plain-text fallback).
    pub recommended: bool,
    /// The handler ordinary Open would actually use, if it is visible in the chooser.
    pub is_default: bool,
}

/// Why a file can't be opened with its default application. The text is for logs and tests;
/// what the user reads is the app's.
#[derive(Debug, thiserror::Error)]
pub enum OpenError {
    /// The desktop's own dialog could not be asked: no portal (no D-Bus session, or no
    /// `org.freedesktop.portal.Desktop`), or it said no.
    #[error("the desktop's dialog is not available: {0}")]
    Portal(String),
    /// No application is associated with the file's type.
    #[error("no application is the default for {mime}")]
    NoDefault {
        /// The MIME type.
        mime: String,
    },
    /// One is, but it is not installed: its desktop entry is nowhere to be found, or says so.
    #[error("{id}, the default for {mime}, is not installed")]
    Missing {
        /// The application's id.
        id: String,
        /// The MIME type.
        mime: String,
    },
    /// The application runs in a terminal, which Arke can't open yet.
    #[error("{app} runs in a terminal")]
    Terminal {
        /// The application's name.
        app: String,
    },
    /// The application is started over D-Bus only, which Arke can't do yet.
    #[error("{app} starts over D-Bus only")]
    DbusOnly {
        /// The application's name.
        app: String,
    },
    /// Its command line has no place for a file.
    #[error("{app} takes no file on its command line")]
    TakesNoFile {
        /// The application's name.
        app: String,
    },
    /// Its `Exec` line names no program.
    #[error("{app} has an empty command line")]
    NoCommand {
        /// The application's name.
        app: String,
    },
    /// Starting it failed.
    #[error("starting {app} failed: {source}")]
    Spawn {
        /// The application's name.
        app: String,
        /// Why.
        #[source]
        source: std::io::Error,
    },
}

/// A folder's type, as the shared MIME database names it.
pub const DIRECTORY: &str = "inode/directory";

/// The type of any file when nothing more specific is known.
pub const OCTET_STREAM: &str = "application/octet-stream";

/// The MIME type of a file called `name` as the desktop names it: by the name's globs in the
/// shared MIME database under the `data` folders (`mime/globs2`, the heaviest match winning),
/// else by the common suffixes, else [`OCTET_STREAM`]. The contents are not looked at, so a
/// file whose name says nothing is "unknown" here.
pub fn mime_type_of(name: &str, data: &[PathBuf]) -> String {
    data.iter()
        .filter_map(|dir| globs(&dir.join("mime/globs2")))
        .flatten()
        .filter(|glob| glob.matches(name))
        .max_by_key(|glob| (glob.weight, glob.pattern.len()))
        .map_or_else(|| fallback_type(name).to_owned(), |glob| glob.mime)
}

/// One line of a `globs2` file: `weight:type:pattern[:flags]` (`cs` for case-sensitive).
#[derive(Debug, PartialEq, Eq)]
struct Glob {
    weight: u32,
    mime: String,
    pattern: String,
    case_sensitive: bool,
}

/// The globs of one `globs2` file, in its order. `None` where there is no such file.
fn globs(file: &Path) -> Option<Vec<Glob>> {
    let text = std::fs::read_to_string(file).ok()?;
    Some(text.lines().filter_map(parse_glob).collect())
}

fn parse_glob(line: &str) -> Option<Glob> {
    let mut fields = line.splitn(4, ':');
    let weight = fields.next()?.parse().ok()?;
    let mime = fields.next()?.to_owned();
    let pattern = fields.next()?.to_owned();
    let case_sensitive = fields
        .next()
        .is_some_and(|flags| flags.split(',').any(|flag| flag == "cs"));
    Some(Glob {
        weight,
        mime,
        pattern,
        case_sensitive,
    })
}

impl Glob {
    /// Whether the file name matches: a pattern is a suffix (`*.txt`) or a whole name
    /// (`Makefile`), in lower case unless the glob is case-sensitive.
    fn matches(&self, name: &str) -> bool {
        let equal = |a: &str, b: &str| {
            if self.case_sensitive {
                a == b
            } else {
                a.eq_ignore_ascii_case(b)
            }
        };
        match self.pattern.strip_prefix('*') {
            // `*.txt`: the end of the name. A bare `*` is no pattern.
            Some(suffix) if !suffix.is_empty() => {
                name.len() >= suffix.len()
                    && name.is_char_boundary(name.len() - suffix.len())
                    && equal(&name[name.len() - suffix.len()..], suffix)
            }
            // No star: the whole name.
            None => equal(&self.pattern, name),
            Some(_) => false,
        }
    }
}

/// The types of the file names every desktop knows, for a system without the shared MIME
/// database: by lower-case suffix (with its dot) or whole name.
fn fallback_type(name: &str) -> &'static str {
    let lower = name.to_ascii_lowercase();
    let suffix = |suffixes: &[&str]| suffixes.iter().any(|suffix| lower.ends_with(suffix));
    let whole = |names: &[&str]| names.iter().any(|whole| lower == *whole);
    if suffix(&[".txt", ".log"])
        || whole(&["readme", "license", "copying", "makefile", "dockerfile"])
    {
        "text/plain"
    } else if suffix(&[".md"]) {
        "text/markdown"
    } else if suffix(&[".pdf"]) {
        "application/pdf"
    } else if suffix(&[".png"]) {
        "image/png"
    } else if suffix(&[".jpg", ".jpeg"]) {
        "image/jpeg"
    } else if suffix(&[".gif"]) {
        "image/gif"
    } else if suffix(&[".webp"]) {
        "image/webp"
    } else if suffix(&[".svg"]) {
        "image/svg+xml"
    } else if suffix(&[".bmp"]) {
        "image/bmp"
    } else if suffix(&[".html", ".htm"]) {
        "text/html"
    } else if suffix(&[".mp4", ".m4v"]) {
        "video/mp4"
    } else if suffix(&[".mkv"]) {
        "video/x-matroska"
    } else if suffix(&[".webm"]) {
        "video/webm"
    } else if suffix(&[".mp3"]) {
        "audio/mpeg"
    } else if suffix(&[".flac"]) {
        "audio/flac"
    } else if suffix(&[".ogg"]) {
        "audio/ogg"
    } else if suffix(&[".wav"]) {
        "audio/x-wav"
    } else if suffix(&[".zip"]) {
        "application/zip"
    } else if suffix(&[".tar"]) {
        "application/x-tar"
    } else if suffix(&[".gz"]) {
        "application/gzip"
    } else if suffix(&[".bz2"]) {
        "application/x-bzip"
    } else if suffix(&[".xz"]) {
        "application/x-xz"
    } else if suffix(&[".7z"]) {
        "application/x-7z-compressed"
    } else if suffix(&[".rar"]) {
        "application/vnd.rar"
    } else if suffix(&[".json"]) {
        "application/json"
    } else if suffix(&[".xml"]) {
        "application/xml"
    } else if suffix(&[".sh"]) {
        "application/x-shellscript"
    } else if suffix(&[".desktop"]) {
        "application/x-desktop"
    } else {
        OCTET_STREAM
    }
}

/// The first usable handler: exact defaults, added associations, cache and advertised types,
/// then the same sources for `text/plain` if this is a more specific text type.
pub fn default_application(
    mime: &str,
    dirs: &Dirs,
    locale: &str,
) -> Result<Application, OpenError> {
    resolve(mime, dirs, locale, Selection::Default, 1)?
        .pop()
        .map(|candidate| candidate.app)
        .ok_or_else(|| OpenError::NoDefault {
            mime: mime.to_owned(),
        })
}

fn id_stem(id: &str) -> &str {
    id.strip_suffix(".desktop").unwrap_or(id)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Selection {
    Default,
    Shortcuts,
    Chooser,
}

/// Opening and the chooser share the order and command checks. Only the explicit chooser
/// can request other installed applications after exhausting associated handlers.
fn resolve(
    mime: &str,
    dirs: &Dirs,
    locale: &str,
    selection: Selection,
    limit: usize,
) -> Result<Vec<AppCandidate>, OpenError> {
    let mut apps = Vec::new();
    if limit == 0 {
        return Ok(apps);
    }
    let lists: Vec<_> = dirs
        .config
        .iter()
        .map(|dir| dir.join("mimeapps.list"))
        .chain(
            dirs.data
                .iter()
                .map(|dir| dir.join("applications/mimeapps.list")),
        )
        .filter_map(|file| std::fs::read_to_string(file).ok().map(|s| Ini::parse(&s)))
        .collect();
    let plain = (mime.starts_with("text/") && mime != "text/plain").then_some("text/plain");
    let mut removed = HashSet::new();
    let mut seen = HashSet::new();
    // Whether Exec accepts one target depends on its field codes, not the name of the file.
    let target = [Target::File(PathBuf::new())];
    let mut first_error = None;
    let mut found_default = false;
    let tiers = std::iter::once(mime).chain(plain).map(Some);
    for ty in tiers.chain((selection == Selection::Chooser).then_some(None)) {
        for (id, explicit_default) in handler_ids(ty, &lists, dirs, locale, &mut removed) {
            if !seen.insert(id_stem(&id).to_owned()) {
                continue;
            }
            let Some(app) = application(&id, &dirs.data, locale) else {
                if explicit_default && selection == Selection::Default {
                    first_error.get_or_insert_with(|| OpenError::Missing {
                        id,
                        mime: mime.to_owned(),
                    });
                }
                continue;
            };
            let hidden = app.entry.get_bool("NoDisplay", locale) == Some(true);
            if hidden && selection == Selection::Shortcuts {
                continue;
            }
            if let Err(error) = app.command(&target) {
                first_error.get_or_insert(error);
                continue;
            }
            let recommended = ty.is_some();
            let is_default = recommended && !found_default;
            found_default |= is_default;
            // An explicitly associated NoDisplay handler can be the default without being
            // shown. Don't accidentally badge its first visible alternative as the default.
            if hidden && selection == Selection::Chooser {
                continue;
            }
            apps.push(AppCandidate {
                app,
                recommended,
                is_default,
            });
            if apps.len() == limit {
                return Ok(apps);
            }
        }
    }
    if apps.is_empty() && let Some(error) = first_error {
        return Err(error);
    }
    Ok(apps)
}

/// One specificity tier (`None`: other visible applications). Apply removals as we descend
/// through association files, not retroactively to higher-priority choices. Carry removals on
/// to less specific types so an explicitly removed Markdown editor doesn't reappear there.
fn handler_ids<'a>(
    mime: Option<&'a str>,
    lists: &[Ini],
    dirs: &'a Dirs,
    locale: &'a str,
    removed: &'a mut HashSet<String>,
) -> impl Iterator<Item = (String, bool)> + use<'a> {
    let (mut defaults, mut added) = (Vec::new(), Vec::new());
    if let Some(mime) = mime {
        for ini in lists {
            if let Some(group) = ini.group("Removed Associations") {
                for id in group.get_list(mime, locale) {
                    removed.insert(id_stem(&id).to_owned());
                }
            }
            for (section, ids) in [
                ("Default Applications", &mut defaults),
                ("Added Associations", &mut added),
            ] {
                if let Some(group) = ini.group(section) {
                    ids.extend(
                        group.get_list(mime, locale).into_iter().filter(|id| !removed.contains(id_stem(id))),
                    );
                }
            }
        }
    }
    // Don't scan applications if an earlier source already fills the request.
    let cached = mime.into_iter().flat_map(move |mime| {
        dirs.data.iter().flat_map(move |dir| {
            std::fs::read_to_string(dir.join("applications/mimeinfo.cache"))
                .map(|cache| cache_default(&cache, mime))
                .unwrap_or_default()
        })
    });
    let scanned = std::iter::once_with(move || {
        let mut found = entries_with(mime, dirs, locale);
        found.sort_by_cached_key(|id| id.to_lowercase());
        found
    })
    .flatten();
    let advertised = cached.chain(scanned).filter(move |id| !removed.contains(id_stem(id)));
    defaults
        .into_iter()
        .map(|id| (id, true))
        .chain(added.into_iter().chain(advertised).map(|id| (id, false)))
}

/// The ids a `mimeinfo.cache` lists for `mime`, in its order.
fn cache_default(cache: &str, mime: &str) -> Vec<String> {
    cache
        .lines()
        .find_map(|line| line.strip_prefix(&format!("{mime}=")))
        .map_or_else(Vec::new, |ids| {
            ids.trim_end_matches(';')
                .split(';')
                .filter(|id| !id.is_empty())
                .map(str::to_owned)
                .collect()
        })
}

/// Visible applications with a usable file command, in the same order as [`default_application`].
pub fn applications_for(mime: &str, dirs: &Dirs, locale: &str, limit: usize) -> Vec<Application> {
    resolve(mime, dirs, locale, Selection::Shortcuts, limit)
        .unwrap_or_default()
        .into_iter()
        .map(|candidate| candidate.app)
        .collect()
}

/// All associations first, then the remaining installed applications with local file commands.
pub fn chooser_applications(mime: &str, dirs: &Dirs, locale: &str) -> Vec<AppCandidate> {
    resolve(mime, dirs, locale, Selection::Chooser, usize::MAX).unwrap_or_default()
}

/// Include desktop entries in subdirectories. Follow file symlinks (e.g. exported apps),
/// but not directory symlinks, which can form cycles.
fn desktop_files(root: &Path) -> impl Iterator<Item = PathBuf> {
    let mut stack: Vec<_> = std::fs::read_dir(root).ok().into_iter().collect();
    std::iter::from_fn(move || loop {
        let Some(entry) = stack.last_mut()?.next() else {
            stack.pop();
            continue;
        };
        let Ok(entry) = entry else { continue };
        let path = entry.path();
        if entry.file_type().is_ok_and(|ty| ty.is_dir()) {
            if let Ok(dir) = std::fs::read_dir(path) {
                stack.push(dir);
            }
        } else if path.extension().is_some_and(|e| e == "desktop") && path.is_file() {
            return Some(path);
        }
    })
}

/// Visible desktop entries advertising `mime`, or all visible entries if no type is supplied.
/// Cache the scan briefly because the shortcuts menu asks on the UI thread.
fn entries_with(mime: Option<&str>, dirs: &Dirs, locale: &str) -> Vec<String> {
    type Scan = (std::time::Instant, String, Vec<(String, Vec<String>)>);
    static SCAN: parking_lot::Mutex<Option<Scan>> = parking_lot::Mutex::new(None);
    const KEEP: std::time::Duration = std::time::Duration::from_secs(10);
    let key = dirs
        .data
        .iter()
        .map(|p| p.display().to_string())
        .collect::<Vec<_>>()
        .join(":");
    let mut scan = SCAN.lock();
    let fresh = scan
        .as_ref()
        .is_some_and(|(at, data, _)| at.elapsed() < KEEP && data == &key);
    if !fresh {
        let mut seen = std::collections::HashSet::new();
        let mut found: Vec<(String, Vec<String>)> = Vec::new();
        for dir in &dirs.data {
            let root = dir.join("applications");
            for path in desktop_files(&root) {
                let Some(relative) = path.strip_prefix(&root).ok().and_then(Path::to_str) else {
                    continue;
                };
                let id = relative.replace('/', "-");
                if !seen.insert(id.clone()) {
                    continue;
                }
                let Ok(text) = std::fs::read_to_string(&path) else {
                    continue;
                };
                let ini = Ini::parse(&text);
                let Some(group) = ini.group("Desktop Entry") else {
                    continue;
                };
                if group.get("Type", locale) != Some("Application")
                    || group.get_bool("NoDisplay", locale) == Some(true)
                    || group.get_bool("Hidden", locale) == Some(true)
                    || group.get_bool("Terminal", locale) == Some(true)
                {
                    continue;
                }
                found.push((id, group.get_list("MimeType", locale)));
            }
        }
        *scan = Some((std::time::Instant::now(), key, found));
    }
    scan.as_ref().map_or_else(Vec::new, |(_, _, found)| {
        found
            .iter()
            .filter(|(_, types)| match mime {
                Some(mime) => types.iter().any(|t| t == mime),
                // A scheme-only registration is not an unassociated local-file opener,
                // even if its URL command takes %U and the entry forgot NoDisplay.
                None => {
                    types.is_empty() || types.iter().any(|t| !t.starts_with("x-scheme-handler/"))
                }
            })
            .map(|(id, _)| id.clone())
            .collect()
    })
}

/// An application's action, from its `Actions=` and `[Desktop Action …]` groups: "New Window",
/// "Open as Root"...
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Action {
    /// Its name in the user's language.
    pub name: String,
    /// The `Exec` line, with its field codes.
    pub exec: String,
    /// Its icon's name, where it has one.
    pub icon: Option<String>,
}

/// The application whose id is `id`, from the first `applications` folder that has its entry.
/// An id may name a subfolder with a dash: `foo-bar.desktop` is also `foo/bar.desktop`. `None`
/// for one that says it doesn't exist, isn't an application, or wants a program the system
/// hasn't (`TryExec`).
fn application(id: &str, data: &[PathBuf], locale: &str) -> Option<Application> {
    if id.contains('/') {
        return None;
    }
    let id = if id.ends_with(".desktop") {
        std::borrow::Cow::Borrowed(id)
    } else {
        std::borrow::Cow::Owned(format!("{id}.desktop"))
    };
    let file = data
        .iter()
        .find_map(|dir| entry_path(&dir.join("applications"), &id))?;
    read_application(&id, &file, locale)
}

/// Dashes in a desktop-file ID can be literal dashes or directory separators. Prefer a
/// direct match, and descend only through prefixes that actually exist as directories.
fn entry_path(dir: &Path, id: &str) -> Option<PathBuf> {
    let direct = dir.join(id);
    if direct.is_file() {
        return Some(direct);
    }
    id.match_indices('-').find_map(|(at, _)| {
        let (prefix, suffix) = (&id[..at], &id[at + 1..]);
        if matches!(prefix, "" | "." | "..") {
            return None;
        }
        let sub = dir.join(prefix);
        sub.is_dir().then(|| entry_path(&sub, suffix)).flatten()
    })
}

/// One desktop entry, if it is an application that can be started.
fn read_application(id: &str, file: &Path, locale: &str) -> Option<Application> {
    let text = std::fs::read_to_string(file).ok()?;
    let entry = Ini::parse(&text).group("Desktop Entry")?.clone();
    if entry.get("Type", locale) != Some("Application")
        || entry.get_bool("Hidden", locale) == Some(true)
    {
        return None;
    }
    // A program the entry wants and the system hasn't: the application isn't there.
    if let Some(program) = entry.get("TryExec", locale)
        && !installed(program)
    {
        return None;
    }
    let name = entry.get("Name", locale).unwrap_or(id).trim().to_owned();
    Some(Application {
        id: id.to_owned(),
        name,
        file: file.to_path_buf(),
        entry,
        locale: locale.to_owned(),
    })
}

/// Whether `program` is a file where its name says, or is on the PATH.
fn installed(program: &str) -> bool {
    if program.contains('/') {
        return Path::new(program).is_file();
    }
    std::env::var_os("PATH")
        .is_some_and(|path| std::env::split_paths(&path).any(|dir| dir.join(program).is_file()))
}

/// An `Exec` line made a command: `program` and its words with the field codes expanded for
/// `targets` (`%f`, `%u`, `%c` is `name`, `%k` is `file`, `%%` a percent). `Err` when the line
/// takes no file while there are targets ([`OpenError::TakesNoFile`]), or is empty.
pub fn expand_exec(
    exec: &str,
    name: &str,
    file: &Path,
    icon: Option<&str>,
    targets: &[Target],
) -> Result<Command, OpenError> {
    let named = |error: &dyn Fn(String) -> OpenError| error(name.to_owned());
    let words = split_exec(exec);
    let Some(program) = words.first() else {
        return Err(named(&|app| OpenError::NoCommand { app }));
    };
    let mut command = Command::new(program);
    let mut takes_target = false;
    for word in &words[1..] {
        match word.as_str() {
            // Deprecated codes: nothing.
            "%d" | "%D" | "%n" | "%N" => {}
            "%%" => {
                command.arg("%");
            }
            // A local file, as a path (a URL goes as it is: few programs tell).
            "%f" | "%F" => {
                takes_target = true;
                command.args(targets.iter().map(Target::argument));
            }
            // A local file, as a URL.
            "%u" | "%U" => {
                takes_target = true;
                command.args(targets.iter().map(Target::as_url));
            }
            "%i" => {
                if let Some(icon) = icon {
                    command.arg("--icon").arg(icon);
                }
            }
            "%c" => {
                command.arg(name);
            }
            "%k" => {
                command.arg(file);
            }
            // A word with a code inside it, else the word as it is.
            other => {
                if let Some((word, used_target)) = expanded(other, targets) {
                    takes_target |= used_target;
                    command.arg(word);
                } else {
                    command.arg(other);
                }
            }
        }
    }
    if !takes_target && !targets.is_empty() {
        return Err(named(&|app| OpenError::TakesNoFile { app }));
    }
    Ok(command)
}

impl Application {
    /// The command that starts the application on `targets`: the entry's `Exec` line with its
    /// field codes expanded, run from its `Path` folder. `Err` when the entry can't be started
    /// here ([`OpenError`]).
    pub fn command(&self, targets: &[Target]) -> Result<Command, OpenError> {
        let locale = &self.locale;
        let whole = &self.entry;
        let Some(exec) = whole.get("Exec", locale) else {
            return Err(if whole.get_bool("DBusActivatable", locale) == Some(true) {
                OpenError::DbusOnly {
                    app: self.name.clone(),
                }
            } else {
                OpenError::NoCommand {
                    app: self.name.clone(),
                }
            });
        };
        let icon = whole.get("Icon", locale);
        let mut command = expand_exec(exec, &self.name, &self.file, icon, targets)?;
        if whole.get_bool("Terminal", locale) == Some(true) {
            return Err(OpenError::Terminal {
                app: self.name.clone(),
            });
        }
        if let Some(dir) = whole.get("Path", locale) {
            command.current_dir(dir);
        }
        Ok(command)
    }

    /// The command of one of the entry's [`actions`] on `targets` ([`run_action`] starts it).
    pub fn action_command(
        &self,
        action: &Action,
        targets: &[Target],
    ) -> Result<Command, OpenError> {
        expand_exec(
            &action.exec,
            &self.name,
            &self.file,
            action.icon.as_deref(),
            targets,
        )
    }

    /// The entry's file, parsed again when an action is asked for (the actions aren't kept).
    fn file_of(&self) -> Option<Ini> {
        let text = std::fs::read_to_string(&self.file).ok()?;
        Some(Ini::parse(&text))
    }

    /// Actions declared in `Actions=` and `[Desktop Action …]` groups. These can include
    /// launcher shortcuts such as "New Window" that don't take a target.
    pub fn actions(&self) -> Vec<Action> {
        let locale = &self.locale;
        let ids = self.entry.get_list("Actions", locale);
        if ids.is_empty() {
            return Vec::new();
        }
        let Some(ini) = self.file_of() else {
            return Vec::new();
        };
        ids.into_iter()
            .filter_map(|id| {
                let group = ini.group(&format!("Desktop Action {id}"))?;
                let name = group.get("Name", locale)?.trim().to_owned();
                let exec = group.get("Exec", locale)?;
                let icon = group.get("Icon", locale).map(str::to_owned);
                Some(Action {
                    name,
                    exec: exec.to_owned(),
                    icon,
                })
            })
            .collect()
    }

    /// Starts one of the entry's [`actions`] on `targets`.
    pub fn run_action(&self, action: &Action, targets: &[Target]) -> Result<(), OpenError> {
        let mut command = self.action_command(action, targets)?;
        spawn_detached(&mut command).map_err(|source| OpenError::Spawn {
            app: self.name.clone(),
            source,
        })
    }

    /// Starts the application on `targets` and returns once it has started ([`command`],
    /// [`spawn_detached`]).
    pub fn open(&self, targets: &[Target]) -> Result<(), OpenError> {
        let mut command = self.command(targets)?;
        spawn_detached(&mut command).map_err(|source| OpenError::Spawn {
            app: self.name.clone(),
            source,
        })
    }
}

/// What an application is started on: a local file ([`Target::File`]), or a URL for a program
/// that takes them ([`Target::Url`]: an `https:` page for the browser).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Target {
    /// A local file, as its path.
    File(PathBuf),
    /// A URL, as it is.
    Url(String),
}

impl Target {
    /// What a command line gets for it: a file's path as text, a URL as it is.
    fn argument(&self) -> OsString {
        match self {
            Self::File(path) => path.as_os_str().to_owned(),
            Self::Url(url) => OsString::from(url),
        }
    }

    /// A local file as a `file:` URL for `%u`; a URL stays.
    fn as_url(&self) -> String {
        match self {
            Self::File(path) => file_url(path),
            Self::Url(url) => url.clone(),
        }
    }
}

/// Opens `path` as the desktop does: a folder (`is_dir`) in the default file manager, a file in
/// the default application of its type ([`mime_type_of`], [`default_application`]), with the
/// desktop's own files read from the environment.
pub fn open(path: &Path, is_dir: bool) -> Result<(), OpenError> {
    let dirs = Dirs::from_env();
    let locale = crate::linux::locale::desktop_locale();
    default_for(path, is_dir, &dirs, &locale)?.open(&[Target::File(path.to_path_buf())])
}

/// The application the desktop opens `path` with ([`default_application`]), or the error that
/// says why there is none. The file's type is had by its name alone, from the `data` folders.
pub fn default_for(
    path: &Path,
    is_dir: bool,
    dirs: &Dirs,
    locale: &str,
) -> Result<Application, OpenError> {
    let name = path
        .file_name()
        .map_or_else(String::new, |name| name.to_string_lossy().into_owned());
    let mime = if is_dir {
        DIRECTORY
    } else {
        &mime_type_of(&name, &dirs.data)
    };
    default_application(mime, dirs, locale)
}

/// The MIME type of a URL's scheme, as the desktops associate handlers for it (`https` is
/// `x-scheme-handler/https`).
fn scheme_type(url: &str) -> Option<String> {
    let scheme = url.split_once(':')?.0;
    (scheme
        .chars()
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic())
        && scheme
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '.' | '-')))
    .then(|| format!("x-scheme-handler/{scheme}"))
}

/// Opens `url` in the program the desktop has for its scheme (the browser, for `https`), as
/// `xdg-open` would and without it.
pub fn open_url(url: &str) -> Result<(), OpenError> {
    let mime = scheme_type(url).ok_or_else(|| OpenError::NoDefault {
        mime: url.chars().take(40).collect(),
    })?;
    let dirs = Dirs::from_env();
    let locale = crate::linux::locale::desktop_locale();
    default_application(&mime, &dirs, &locale)?.open(&[Target::Url(url.to_owned())])
}

/// Why no terminal could be started.
#[derive(Debug, thiserror::Error)]
pub enum TerminalError {
    /// Neither a configured terminal nor a known emulator was found.
    #[error("no terminal emulator found: set $TERMINAL or install a terminal emulator")]
    None,
    /// Starting it failed.
    #[error("starting {program} failed: {source}")]
    Spawn {
        /// The program.
        program: String,
        /// Why.
        #[source]
        source: std::io::Error,
    },
}

/// The shells that typing a name in the address bar means a terminal for.
const SHELLS: &[&str] = &["bash", "sh", "zsh", "fish", "dash", "ksh", "csh", "tcsh"];

/// Starts the configured terminal in `dir`, or a known emulator on PATH if none is configured.
pub fn open_terminal(dir: &Path) -> Result<(), TerminalError> {
    let mut command = terminal_command(
        dir,
        std::env::var_os("TERMINAL").as_deref(),
        std::env::var_os("PATH").as_deref(),
    )?;
    spawn_detached(&mut command).map_err(|source| TerminalError::Spawn {
        program: command.get_program().to_string_lossy().into_owned(),
        source,
    })
}

fn terminal_command(
    dir: &Path,
    terminal: Option<&OsStr>,
    path: Option<&OsStr>,
) -> Result<Command, TerminalError> {
    // Respect an explicit command (including its arguments and any spawn error). Otherwise
    // prefer the desktop's launcher and the distribution's alternative to a specific emulator.
    let mut words = terminal.map(split_words).unwrap_or_default().into_iter();
    let program = match words.next() {
        Some(program) => program,
        None => terminal_on_path(path.ok_or(TerminalError::None)?).ok_or(TerminalError::None)?,
    };
    let mut command = Command::new(program);
    command.args(words).current_dir(dir);
    Ok(command)
}

/// A command line typed in the address bar, run in `dir`: its first word is the program (found
/// on the PATH), the rest its arguments, split as a shell would read them. A shell's name opens
/// a terminal in `dir` instead: with no terminal of its own it would end at once.
pub fn run_in(command_line: &str, dir: &Path) -> std::io::Result<()> {
    let words = split_words(OsStr::new(command_line));
    let Some(program) = words.first().map(OsString::from) else {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "no program named",
        ));
    };
    let shell = SHELLS
        .iter()
        .any(|shell| program.to_string_lossy().eq_ignore_ascii_case(shell));
    if shell {
        return open_terminal(dir).map_err(|error| match error {
            TerminalError::None => std::io::Error::other(error.to_string()),
            TerminalError::Spawn { source, .. } => source,
        });
    }
    let mut command = Command::new(program);
    command.args(words).current_dir(dir);
    spawn_detached(&mut command)
}

fn terminal_on_path(path: &OsStr) -> Option<OsString> {
    const CANDIDATES: &[&str] = &[
        "xdg-terminal-exec",
        "x-terminal-emulator",
        "foot",
        "kitty",
        "alacritty",
        "wezterm",
        "ghostty",
        "konsole",
        "gnome-terminal",
        "xfce4-terminal",
        "xterm",
    ];
    CANDIDATES.iter().find_map(|name| {
        std::env::split_paths(path).find_map(|dir| {
            let file = dir.join(name);
            let meta = file.metadata().ok()?;
            if !meta.is_file() || meta.permissions().mode() & 0o111 == 0 {
                return None;
            }
            // Changing to the requested folder must not redirect a relative PATH match.
            std::path::absolute(file).ok().map(PathBuf::into_os_string)
        })
    })
}

/// Splits a command line as a shell reads it: words between spaces, and a stretch in single
/// or double quotes one word (in double quotes a backslash escapes the quote, a backslash and a
/// newline; in single quotes nothing). A backslash anywhere else gives the next byte as it is.
/// Byte for byte, so a name that isn't Unicode is kept.
pub fn split_words(line: &OsStr) -> Vec<OsString> {
    use std::os::unix::ffi::{OsStrExt as _, OsStringExt as _};

    let mut words = Vec::new();
    let mut word: Vec<u8> = Vec::new();
    // Whether a word was begun, so that an empty quoted one (`""`) is a word too.
    let mut begun = false;
    let mut quote: Option<u8> = None;
    let mut escaped = false;
    for &b in line.as_bytes() {
        if escaped {
            escaped = false;
            // In single quotes a backslash is a backslash.
            if quote == Some(b'\'') {
                word.push(b'\\');
            }
            // In double quotes it escapes the quote, a backslash and a newline; elsewhere all.
            let kept = quote != Some(b'"') || matches!(b, b'"' | b'\\' | b'\n');
            // A backslash and a newline in double quotes join the lines.
            if kept && b != b'\n' {
                word.push(b);
            }
            continue;
        }
        match (quote, b) {
            // The quote that closes the quoted stretch.
            (Some(open), b) if b == open => quote = None,
            // Inside single quotes every byte is itself, backslashes too.
            (Some(b'\''), _) => word.push(b),
            (_, b'\\') => escaped = true,
            (None, quoted @ (b'\'' | b'"')) => {
                quote = Some(quoted);
                begun = true;
            }
            (None, b) if b.is_ascii_whitespace() => {
                if begun || !word.is_empty() {
                    begun = false;
                    words.push(OsString::from_vec(std::mem::take(&mut word)));
                }
            }
            (_, b) => word.push(b),
        }
    }
    if escaped {
        word.push(b'\\');
    }
    if begun || !word.is_empty() {
        words.push(OsString::from_vec(word));
    }
    words
}

/// A word with a code inside it (`--file=%f`, `--url=%u`), which the specification leaves to
/// the applications: the first target, in its place. `%%` is a literal percent, not the
/// start of a target code. Return the expanded argument and whether a target was used.
fn expanded(word: &str, targets: &[Target]) -> Option<(OsString, bool)> {
    let mut codes = word.match_indices('%');
    let mut output = OsString::new();
    let mut start = 0;
    let mut used_target = false;
    while let Some((at, _)) = codes.next() {
        let value = match word.as_bytes().get(at + 1) {
            Some(b'%') => {
                codes.next(); // the second percent belongs to this escape
                OsString::from("%")
            }
            Some(b'f' | b'F') if !targets.is_empty() => {
                used_target = true;
                targets[0].argument()
            }
            Some(b'u' | b'U') if !targets.is_empty() => {
                used_target = true;
                targets[0].as_url().into()
            }
            _ => continue,
        };
        output.push(&word[start..at]);
        output.push(value);
        start = at + 2;
    }
    if start == 0 {
        return None;
    }
    output.push(&word[start..]);
    Some((output, used_target))
}

/// The words of an `Exec` line: separated by spaces outside double quotes, with the
/// specification's escapes read.
fn split_exec(exec: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut word = String::new();
    let mut quoted = false;
    let mut chars = exec.chars();
    while let Some(c) = chars.next() {
        match c {
            '"' => quoted = !quoted,
            '\\' => match chars.next() {
                Some('s') => word.push(' '),
                Some('n') => word.push('\n'),
                Some('t') => word.push('\t'),
                Some('r') => word.push('\r'),
                Some(escaped @ ('\\' | '"')) => word.push(escaped),
                Some(other) => {
                    word.push('\\');
                    word.push(other);
                }
                None => word.push('\\'),
            },
            c if c.is_whitespace() && !quoted => {
                if !word.is_empty() {
                    words.push(std::mem::take(&mut word));
                }
            }
            c => word.push(c),
        }
    }
    if !word.is_empty() {
        words.push(word);
    }
    words
}

/// `path` as a URL for a program (`%u`): `file:///home/me/a%20b.txt`, with every byte but the
/// URL's own characters written as `%XX`. Encoding the OS string's bytes keeps non-Unicode names.
pub(crate) fn file_url(path: &Path) -> String {
    use percent_encoding::{AsciiSet, percent_encode};
    use std::os::unix::ffi::OsStrExt as _;

    /// What a URL may hold besides letters and digits (RFC 3986's unreserved characters), and
    /// the path's own `/`.
    const URL: AsciiSet = percent_encoding::NON_ALPHANUMERIC
        .remove(b'-')
        .remove(b'.')
        .remove(b'_')
        .remove(b'~')
        .remove(b'/');
    format!(
        "file://{}",
        percent_encode(path.as_os_str().as_bytes(), &URL)
    )
}

/// Starts `command` on its own: in a process group of its own, so a signal to Arke's (a
/// terminal's Ctrl+C) doesn't reach it; with none of Arke's streams; and waited for on a thread
/// of its own, so that it leaves no zombie. Returns once it has started.
pub fn spawn_detached(command: &mut Command) -> std::io::Result<()> {
    use std::os::unix::process::CommandExt as _;
    command
        .process_group(0)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    let mut child = command.spawn()?;
    crate::spawn_thread(&format!("reap-{}", child.id()), move || {
        let _ = child.wait();
    });
    Ok(())
}

/// The program of `command` and its arguments, as text (for tests).
#[cfg(test)]
pub(crate) fn words_of(command: &Command) -> (String, Vec<String>) {
    (
        command.get_program().to_string_lossy().into_owned(),
        command
            .get_args()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exec_lines_split_into_words() {
        assert_eq!(split_exec("gedit %U"), ["gedit", "%U"]);
        assert_eq!(
            split_exec("/opt/My App/bin/app --open \"%f\""),
            ["/opt/My", "App/bin/app", "--open", "%f"]
        );
        assert_eq!(split_exec("app a\\sb c"), ["app", "a b", "c"]);
        assert_eq!(
            split_exec("app \"two  words\" x"),
            ["app", "two  words", "x"]
        );
        assert_eq!(split_exec("app"), ["app"]);
        assert!(split_exec("").is_empty());
    }

    #[test]
    fn file_urls_are_percent_encoded() {
        assert_eq!(
            file_url(Path::new("/home/me/a b.txt")),
            "file:///home/me/a%20b.txt"
        );
        assert_eq!(file_url(Path::new("/tmp/x#y?z")), "file:///tmp/x%23y%3Fz");
        assert_eq!(file_url(Path::new("/tmp/100%")), "file:///tmp/100%25");
        assert_eq!(
            file_url(Path::new("/tmp/a-b_c.d~e")),
            "file:///tmp/a-b_c.d~e"
        );
    }

    #[test]
    fn common_names_have_a_type_without_a_database() {
        assert_eq!(fallback_type("README"), "text/plain");
        assert_eq!(fallback_type("Photo.JPG"), "image/jpeg");
        assert_eq!(fallback_type("archive.tar.gz"), "application/gzip");
        assert_eq!(fallback_type("no-such-ext.zzzz"), OCTET_STREAM);
    }

    #[test]
    fn globs_match_by_suffix_or_whole_name_with_case() {
        let glob = |pattern: &str, cs: bool, weight: u32, mime: &str| Glob {
            weight,
            mime: mime.into(),
            pattern: pattern.into(),
            case_sensitive: cs,
        };
        let txt = glob("*.txt", false, 50, "text/plain");
        assert!(txt.matches("notes.TXT"));
        assert!(!txt.matches("notes.txt.bak"));
        assert!(glob("*.txt", true, 50, "text/plain").matches("notes.txt"));
        assert!(!glob("*.txt", true, 50, "text/plain").matches("notes.TXT"));
        assert!(glob("Makefile", false, 50, "text/x-makefile").matches("makefile"));
        assert!(!glob("*", false, 50, "text/x-any").matches("anything"));
        assert!(!txt.matches(".txt".strip_prefix('.').unwrap_or("txt")));
        assert_eq!(
            parse_glob("50:text/x-python:*.py:cs"),
            Some(glob("*.py", true, 50, "text/x-python"))
        );
        assert_eq!(parse_glob("broken"), None);
    }

    #[test]
    fn mime_types_come_from_the_database_and_fall_back() {
        let tmp = tempfile::tempdir().unwrap();
        let data = tmp.path().join("share");
        std::fs::create_dir_all(data.join("mime")).unwrap();
        std::fs::write(
            data.join("mime/globs2"),
            "50:image/jpeg:*.jpg\n50:image/jpeg:*.jpeg\n80:image/x-xcf:*.xcf:cs\n50:text/x-c++src:*.cpp\n",
        )
        .unwrap();
        let dirs = [data];
        assert_eq!(mime_type_of("a.JPG", &dirs), "image/jpeg");
        assert_eq!(mime_type_of("a.xcf", &dirs), "image/x-xcf");
        assert_eq!(mime_type_of("a.XCF", &dirs), OCTET_STREAM);
        assert_eq!(mime_type_of("a.cpp", &dirs), "text/x-c++src");
        // No database: the common names still have their types.
        let none = [tmp.path().join("nowhere")];
        assert_eq!(mime_type_of("a.png", &none), "image/png");
        assert_eq!(mime_type_of("whatever", &none), OCTET_STREAM);
    }

    fn desktop(dirs: &Dirs, file: &str, name: &str, body: &str) {
        let file = dirs.data[0].join("applications").join(file);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(
            file,
            format!("[Desktop Entry]\nType=Application\nName={name}\n{body}"),
        )
        .unwrap();
    }

    fn setup() -> (tempfile::TempDir, Dirs) {
        let tmp = tempfile::tempdir().unwrap();
        let (system, user) = (tmp.path().join("usr"), tmp.path().join("home"));
        let dirs = Dirs {
            config: vec![user.clone(), system.join("etc")],
            data: vec![user.clone(), system.join("share")],
        };
        for dir in dirs.config.iter().chain(&dirs.data) {
            let _ = std::fs::create_dir_all(dir);
        }
        // The system's defaults: an absent application first, then one that is there; one that
        // says it is hidden; one the user then removed.
        std::fs::write(
            system.join("etc/mimeapps.list"),
            "[Default Applications]\ntext/plain=absent.desktop;org.system.Editor.desktop\nimage/png=hidden.desktop\nvideo/mp4=player.desktop\n",
        )
        .unwrap();
        std::fs::write(
            user.join("mimeapps.list"),
            "[Removed Associations]\nvideo/mp4=player.desktop\n[Default Applications]\napplication/pdf=absent.desktop\n",
        )
        .unwrap();
        desktop(
            &dirs,
            "mine.desktop",
            "My Editor",
            "Exec=my-edit --file %f %i %c %%\nIcon=editor\nPath=/tmp\n",
        );
        desktop(
            &dirs,
            "org.system.Editor.desktop",
            "System Editor",
            "Exec=sys-edit %U\nName[zh_CN]=系统编辑器\n",
        );
        desktop(
            &dirs,
            "player.desktop",
            "Player",
            "Exec=play %U --name=%u\n",
        );
        desktop(
            &dirs,
            "term.desktop",
            "Term",
            "Exec=vim %f\nTerminal=true\n",
        );
        desktop(
            &dirs,
            "hidden.desktop",
            "Hidden",
            "Exec=hidden %f\nHidden=true\n",
        );
        desktop(
            &dirs,
            "absent.desktop",
            "Absent",
            "Exec=absent %f\nTryExec=no-such-program-anywhere\n",
        );
        desktop(
            &dirs,
            "link.desktop",
            "A Link",
            "Type=Link\nURL=https://example.com\n",
        );
        desktop(&dirs, "sub/dir.desktop", "Sub", "Exec=sub %f\n");
        (tmp, dirs)
    }

    /// The user's association comes before the system's; one the user removed, that is hidden,
    /// absent, or no application is skipped; and the command line is the entry's, with the file
    /// in it.
    #[test]
    fn the_users_association_comes_before_the_systems() {
        let (_tmp, dirs) = setup();
        let editor = default_application("text/plain", &dirs, "").unwrap();
        assert_eq!(editor.id, "org.system.Editor.desktop");
        assert_eq!(editor.name, "System Editor");
        assert_eq!(
            default_application("text/plain", &dirs, "zh_CN")
                .unwrap()
                .name,
            "系统编辑器"
        );
        // The user's own choice, in the user's file.
        std::fs::write(
            dirs.config[0].join("mimeapps.list"),
            "[Default Applications]\ntext/plain=mine.desktop\n",
        )
        .unwrap();
        assert_eq!(
            default_application("text/plain", &dirs, "").unwrap().id,
            "mine.desktop"
        );
        // An id with a dash names a subfolder.
        std::fs::write(
            dirs.config[0].join("mimeapps.list"),
            "[Default Applications]\nx/x=sub-dir.desktop\n",
        )
        .unwrap();
        let sub = default_application("x/x", &dirs, "").unwrap();
        assert_eq!(
            (sub.id.as_str(), sub.name.as_str()),
            ("sub-dir.desktop", "Sub")
        );
        assert!(sub.file.ends_with("applications/sub/dir.desktop"));
        assert_eq!(application("link.desktop", &dirs.data, ""), None);
    }

    #[test]
    fn the_command_line_is_the_entries_with_the_file_in_it() {
        let (_tmp, dirs) = setup();
        let mine = application("mine.desktop", &dirs.data, "").unwrap();
        let command = mine
            .command(&[Target::File(PathBuf::from("/home/me/a b.txt"))])
            .unwrap();
        assert_eq!(words_of(&command).0, "my-edit");
        assert_eq!(
            words_of(&command).1,
            [
                "--file",
                "/home/me/a b.txt",
                "--icon",
                "editor",
                "My Editor",
                "%"
            ]
        );
        assert_eq!(command.get_current_dir(), Some(Path::new("/tmp")));
        // An application whose command line has no place for a file is not started on one.
        std::fs::write(
            dirs.data[0].join("applications/nofile.desktop"),
            "[Desktop Entry]\nType=Application\nName=No File\nExec=nofile --view\n",
        )
        .unwrap();
        let nofile = application("nofile.desktop", &dirs.data, "").unwrap();
        assert!(matches!(
            nofile.command(&[Target::File(PathBuf::from("/x"))]),
            Err(OpenError::TakesNoFile { app }) if app == "No File"
        ));
        assert!(nofile.command(&[]).is_ok());
        // A code inside a word gets the file in its place.
        let player = application("player.desktop", &dirs.data, "").unwrap();
        let command = player
            .command(&[Target::File(PathBuf::from("/v/one.mp4"))])
            .unwrap();
        assert_eq!(
            words_of(&command),
            (
                "play".into(),
                vec![
                    "file:///v/one.mp4".to_owned(),
                    "--name=file:///v/one.mp4".to_owned()
                ]
            )
        );
    }

    #[test]
    fn what_cannot_start_says_why() {
        let (_tmp, dirs) = setup();
        let term = application("term.desktop", &dirs.data, "").unwrap();
        assert!(matches!(
            term.command(&[Target::File(PathBuf::from("/x"))]),
            Err(OpenError::Terminal { app }) if app == "Term"
        ));
        // Associated, but not installed.
        assert!(matches!(
            default_application("application/pdf", &dirs, ""),
            Err(OpenError::Missing { id, mime }) if id == "absent.desktop" && mime == "application/pdf"
        ));
        // Associated, and hidden: not a candidate, and named as the one that was.
        assert!(matches!(
            default_application("image/png", &dirs, ""),
            Err(OpenError::Missing { id, .. }) if id == "hidden.desktop"
        ));
        // The system's default, removed by the user: as if there were none.
        assert!(matches!(
            default_application("video/mp4", &dirs, ""),
            Err(OpenError::NoDefault { mime }) if mime == "video/mp4"
        ));
        assert!(matches!(
            default_application("audio/ogg", &dirs, ""),
            Err(OpenError::NoDefault { mime }) if mime == "audio/ogg"
        ));
        assert_eq!(application("absent.desktop", &dirs.data, ""), None);
    }

    #[test]
    fn command_lines_split_as_a_shell_reads_them() {
        let words = |line: &str| {
            split_words(std::ffi::OsStr::new(line))
                .iter()
                .map(|word| word.to_string_lossy().into_owned())
                .collect::<Vec<_>>()
        };
        assert_eq!(words("code ."), ["code", "."]);
        assert_eq!(
            words(r#"vim "my file.txt" -R"#),
            ["vim", "my file.txt", "-R"]
        );
        assert_eq!(words("it\\'s 'one word'"), ["it's", "one word"]);
        assert_eq!(words(r#"a\ b "c\"d" 'e\\f'"#), ["a b", "c\"d", "e\\\\f"]);
        assert_eq!(words(r#""\"" x"#), ["\"", "x"]);
        assert_eq!(words(r#""\" x""#), ["\" x"]);
        assert_eq!(words(r#""""#), [""]);
        assert!(words("   ").is_empty());
        assert_eq!(words("a\\"), ["a\\"]);
    }

    #[test]
    fn markdown_without_a_default_opens_with_a_plain_text_handler() {
        let (_tmp, dirs) = setup();
        desktop(&dirs, "no-file.desktop", "No File", "Exec=no-file\n");
        std::fs::remove_file(dirs.config[1].join("mimeapps.list")).unwrap();
        std::fs::write(
            dirs.data[0].join("applications/mimeinfo.cache"),
            "[MIME Cache]\ntext/plain=term.desktop;no-file.desktop;org.system.Editor.desktop;\n",
        )
        .unwrap();
        let path = Path::new("/docs/meeting notes.md");
        let app = default_for(path, false, &dirs, "").unwrap();
        let command = app.command(&[Target::File(path.to_owned())]).unwrap();
        assert_eq!(words_of(&command), ("sys-edit".into(), vec!["file:///docs/meeting%20notes.md".into()]));
        let chooser = chooser_applications("text/markdown", &dirs, "");
        assert!(chooser[0].is_default && chooser[0].recommended);
        assert_eq!(chooser[0].app.id, app.id);
        assert!(chooser[1..].iter().all(|row| !row.is_default && !row.recommended));
        assert!(applications_for("application/octet-stream", &dirs, "", 1).is_empty());
    }

    #[test]
    fn markdown_associations_precede_plain_text_and_respect_removals() {
        let (_tmp, dirs) = setup();
        for id in ["blocked", "scanned", "cached"] {
            desktop(&dirs, &format!("{id}.desktop"), id, "Exec=view %f\nMimeType=text/markdown;text/plain;\n");
        }
        std::fs::write(
            dirs.config[0].join("mimeapps.list"),
            "[Removed Associations]\ntext/markdown=blocked.desktop;\n\
             [Added Associations]\ntext/markdown=mine.desktop;\ntext/plain=blocked;\n",
        )
        .unwrap();
        std::fs::write(
            dirs.config[1].join("mimeapps.list"),
            "[Removed Associations]\ntext/markdown=mine.desktop;\n\
             [Default Applications]\ntext/plain=org.system.Editor.desktop;\n",
        )
        .unwrap();
        std::fs::write(
            dirs.data[0].join("applications/mimeinfo.cache"),
            "[MIME Cache]\ntext/markdown=blocked.desktop;cached.desktop;\n",
        )
        .unwrap();
        let app = default_for(Path::new("/docs/notes.md"), false, &dirs, "").unwrap();
        assert_eq!(app.id, "mine.desktop");
        let apps = applications_for("text/markdown", &dirs, "", 8);
        let names: Vec<_> = apps.iter().map(|app| app.name.as_str()).collect();
        assert_eq!(names, ["My Editor", "cached", "scanned", "System Editor"]);
        let choices = chooser_applications("text/markdown", &dirs, "");
        let recommended: Vec<_> = choices
            .iter()
            .take_while(|row| row.recommended)
            .map(|row| row.app.name.as_str())
            .collect();
        assert_eq!(recommended, names);
        let others: Vec<_> = choices[recommended.len()..]
            .iter()
            .map(|row| {
                assert!(!row.recommended && !row.is_default);
                row.app.id.as_str()
            })
            .collect();
        assert_eq!(others, ["player.desktop", "sub-dir.desktop"]);
        assert_eq!(choices.iter().filter(|row| row.is_default).count(), 1);
        assert!(choices[0].is_default);
    }

    #[test]
    fn hidden_default_does_not_badge_another_visible_handler() {
        let (_tmp, dirs) = setup();
        desktop(&dirs, "private.desktop", "Private", "NoDisplay=true\nExec=view %F\n");
        std::fs::write(
            dirs.config[0].join("mimeapps.list"),
            "[Default Applications]\ntext/plain=private.desktop;mine.desktop;\n",
        ).unwrap();
        assert_eq!(default_application("text/plain", &dirs, "").unwrap().id, "private.desktop");
        let choices = chooser_applications("text/plain", &dirs, "");
        assert_eq!(choices[0].app.id, "mine.desktop");
        assert!(choices[0].recommended);
        assert!(choices.iter().all(|row| !row.is_default && row.app.id != "private.desktop"));
    }

    /// A file is opened by its type's application, with the desktop's files as this test laid
    /// them out in `setup`; the real desktop's files are not consulted.
    #[test]
    fn a_file_opens_in_its_default_application() {
        let (_tmp, dirs) = setup();
        let mime = dirs.data[1].join("mime");
        std::fs::create_dir_all(&mime).unwrap();
        std::fs::write(mime.join("globs2"), "50:text/plain:*.txt\n").unwrap();
        let editor = default_for(Path::new("/docs/x.txt"), false, &dirs, "").unwrap();
        assert_eq!(editor.id, "org.system.Editor.desktop");
        assert!(matches!(
            default_for(Path::new("/docs/x.unknownext"), false, &dirs, ""),
            Err(OpenError::NoDefault { .. })
        ));
        // A folder is the file manager's, by its type.
        assert!(matches!(
            default_for(Path::new("/docs"), true, &dirs, ""),
            Err(OpenError::NoDefault { mime }) if mime == DIRECTORY
        ));
    }

    #[test]
    fn terminal_discovery_prefers_configured_choices() {
        let tmp = tempfile::tempdir().unwrap();
        let bin = tmp.path();
        let cwd = bin.join("working folder");
        let select = |terminal: Option<&OsStr>| terminal_command(&cwd, terminal, Some(bin.as_os_str()));
        std::fs::create_dir(bin.join("foot")).unwrap();
        std::fs::write(bin.join("xdg-terminal-exec"), "").unwrap();
        std::fs::set_permissions(bin.join("xdg-terminal-exec"), std::fs::Permissions::from_mode(0o644)).unwrap();
        assert!(matches!(select(None), Err(TerminalError::None)));

        let install = |name: &str| {
            let file = bin.join(name);
            std::fs::write(&file, "").unwrap();
            std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o755)).unwrap();
            file
        };
        for name in ["kitty", "foot", "x-terminal-emulator", "xdg-terminal-exec"] {
            if name == "foot" {
                std::fs::remove_dir(bin.join("foot")).unwrap();
            }
            let expected = install(name);
            let command = select(Some(OsStr::new("   "))).unwrap();
            assert_eq!(command.get_program(), expected.as_os_str());
            assert_eq!(command.get_current_dir(), Some(cwd.as_path()));
        }
        let command = select(Some(OsStr::new("my-terminal --title 'two words'"))).unwrap();
        assert_eq!(command.get_program(), "my-terminal");
        assert!(command.get_args().eq(["--title", "two words"]));
        assert_eq!(command.get_current_dir(), Some(cwd.as_path()));
    }

    #[test]
    fn running_a_command_reports_invalid_input_or_spawn_errors() {
        let tmp = tempfile::tempdir().unwrap();
        let error = run_in("", tmp.path()).unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::InvalidInput);
        assert!(run_in("no-such-program-anywhere-xyz", tmp.path()).is_err());
        run_in("true", tmp.path()).unwrap();
    }

    /// A started program doesn't die with Arke, and none is left to be waited for.
    #[test]
    fn a_started_program_is_on_its_own() {
        let (_tmp, dirs) = setup();
        std::fs::write(
            dirs.data[0].join("applications/sleep.desktop"),
            "[Desktop Entry]\nType=Application\nName=Sleep\nExec=sleep 30\n",
        )
        .unwrap();
        let app = application("sleep.desktop", &dirs.data, "").unwrap();
        app.open(&[]).unwrap();
    }
}

/// A setting of the desktop's toolkits, as GTK's `settings.ini` (`~/.config/gtk-3.0/settings.ini`
/// and `gtk-4.0`'s, the user's own) and KDE's `kdeglobals` have it: the value of `key` in the
/// group `group` of the first file that has it. The variables are read on every call.
pub fn desktop_setting(group: &str, key: &str) -> Option<String> {
    let config = std::env::var_os("XDG_CONFIG_HOME")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".config")))?;
    ["gtk-4.0/settings.ini", "gtk-3.0/settings.ini", "kdeglobals"]
        .into_iter()
        .filter_map(|file| std::fs::read_to_string(config.join(file)).ok())
        .filter_map(|text| Ini::parse(&text).group(group).cloned())
        .find_map(|settings| {
            settings
                .get(key, "")
                .map(str::trim)
                .filter(|v| !v.is_empty())
                .map(ToOwned::to_owned)
        })
}

/// The setting as a number (GTK writes `400`, KDE `0`).
pub fn desktop_number(group: &str, key: &str) -> Option<f64> {
    desktop_setting(group, key)?.parse().ok()
}

/// Whether the desktop animates its windows and controls: GTK's `gtk-enable-animations` (on
/// unless `false`), and KDE's `AnimationDurationFactor` (off at `0`). On where neither says.
pub fn animations_enabled() -> bool {
    if desktop_setting("Settings", "gtk-enable-animations").is_some_and(|value| value == "false") {
        return false;
    }
    !matches!(desktop_number("KDE", "AnimationDurationFactor"), Some(factor) if factor == 0.)
}

#[cfg(test)]
mod settings_tests {
    use super::*;

    #[test]
    fn settings_are_read_from_whichever_file_has_them() {
        let ini = Ini::parse(
            "[Settings]\ngtk-enable-animations=false\ngtk-double-click-time=250\n[KDE]\nAnimationDurationFactor=0\n",
        );
        assert_eq!(
            ini.group("Settings")
                .unwrap()
                .get("gtk-enable-animations", "")
                .map(str::trim),
            Some("false")
        );
        // A value that is no number is none.
        assert_eq!(
            Ini::parse("[Settings]\nx=abc\n")
                .group("Settings")
                .unwrap()
                .get("x", "")
                .and_then(|v| v.parse::<f64>().ok()),
            None
        );
    }
}

/// The name of the type of `*.<ext>` files as the shared MIME database has it (`Python
/// script`), in the user's language, but only where an application is associated with the type.
/// As on Windows, where the system's own name is taken for an extension some program registered,
/// and Arke's own for any other. Background thread: reads a file or two.
pub fn registered_type_name(ext: &str) -> Option<String> {
    let dirs = Dirs::from_env();
    let locale = crate::linux::locale::desktop_locale();
    let mime = mime_type_of(&format!("name.{ext}"), &dirs.data);
    default_application(&mime, &dirs, &locale).ok()?;
    // Only the database's name in the user's language: Arke's own table has the type in every
    // language, where the database has it in English only.
    type_name_in_language(&mime, &dirs.data, &locale)
}

/// The `comment` of the type's file in the MIME database (`mime/<type>.xml` under the `data`
/// folders): the one in `locale`'s language (`zh_CN` or `zh`), else the plain one.
pub fn type_name(mime: &str, data: &[PathBuf], locale: &str) -> Option<String> {
    let file = type_file(mime, data)?;
    type_name_in_language(mime, data, locale).or_else(|| {
        comments(&file)
            .find(|(lang, _)| lang.is_empty())
            .map(|(_, text)| text)
    })
}

/// [`type_name`] only in the user's language: `None` where the database has the type in English
/// (only), whatever `locale` is.
pub fn type_name_in_language(mime: &str, data: &[PathBuf], locale: &str) -> Option<String> {
    let file = type_file(mime, data)?;
    let language = locale
        .split(['.', '@'])
        .next()
        .filter(|part| !part.is_empty());
    comments(&file)
        .find(|(lang, _)| language.is_some_and(|language| lang == language))
        .map(|(_, text)| text)
}

/// The type's XML: its own file (`mime/<type>.xml`, a desktop's or a user's addition), else
/// its block in one of the database's packages (`mime/packages/*.xml`, where most types are).
fn type_file(mime: &str, data: &[PathBuf]) -> Option<String> {
    // The type's own file (`mime/<type>.xml`, a desktop's or a user's addition), else its block
    // in one of the database's packages (`mime/packages/*.xml`, where most of the types are).
    let file = data
        .iter()
        .find_map(|dir| std::fs::read_to_string(dir.join("mime").join(format!("{mime}.xml"))).ok());
    let file = match file {
        Some(file) => file,
        None => data.iter().find_map(|dir| {
            let packages = dir.join("mime/packages");
            let read = std::fs::read_dir(&packages).ok()?;
            read.flatten().find_map(|entry| {
                let text = std::fs::read_to_string(entry.path()).ok()?;
                type_block(&text, mime).map(str::to_owned)
            })
        })?,
    };
    Some(file)
}

/// The `<mime-type type="mime">…</mime-type>` block of a database package.
fn type_block<'a>(xml: &'a str, mime: &str) -> Option<&'a str> {
    let start = xml.find(&format!("<mime-type type=\"{mime}\""))?;
    let rest = &xml[start..];
    let end = rest.find("</mime-type>")?;
    Some(&rest[..end])
}

/// The `<comment>` elements of a MIME type's file: their language (`xml:lang`, empty for none)
/// and their text.
fn comments(xml: &str) -> impl Iterator<Item = (String, String)> {
    xml.split("<comment").skip(1).filter_map(|rest| {
        let end = rest.find('>')?;
        let tag = &rest[..end];
        // ` xml:lang="zh_CN"`: the value between the quotes.
        let language = tag.split('"').nth(1).unwrap_or_default().to_owned();
        let text = rest[end + 1..].split("</comment>").next()?;
        Some((language, xml_text(text.trim())))
    })
}

/// The entities of a small XML text, as it is typed by hand.
fn xml_text(text: &str) -> String {
    text.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&amp;", "&")
}

#[cfg(test)]
mod type_name_tests {
    use super::*;

    const XML: &str = "<?xml version=\"1.0\" encoding=\"utf-8\"?>
<mime-type xmlns=\"http://www.freedesktop.org/standards/shared-mime-info\" type=\"text/x-python\">
  <comment>Python script</comment>
  <comment xml:lang=\"zh_CN\">Python 脚本</comment>
  <comment xml:lang=\"zh\">Python 腳本</comment>
  <sub-class-of type=\"application/x-executable\"/>
</mime-type>
";

    #[test]
    fn type_names_come_in_the_users_language() {
        let tmp = tempfile::tempdir().unwrap();
        // Each type's file is under its category's folder, as the database is laid out.
        let text = tmp.path().join("share/mime/text");
        std::fs::create_dir_all(&text).unwrap();
        std::fs::write(text.join("x-python.xml"), XML).unwrap();
        let dirs = [tmp.path().join("share"), tmp.path().join("nowhere")];
        assert_eq!(
            type_name("text/x-python", &dirs, "zh_CN.UTF-8").as_deref(),
            Some("Python 脚本")
        );
        assert_eq!(
            type_name("text/x-python", &dirs, "zh").as_deref(),
            Some("Python 腳本")
        );
        assert_eq!(
            type_name("text/x-python", &dirs, "de_DE").as_deref(),
            Some("Python script")
        );
        assert_eq!(
            type_name("text/x-python", &dirs, "").as_deref(),
            Some("Python script")
        );
        assert_eq!(type_name("application/x-none", &dirs, "de"), None);
        assert_eq!(xml_text("&lt;a &amp; b&gt;"), "<a & b>");
    }
}

/// An item of KDE's service menus (`kio/servicemenus/*.desktop`): what Dolphin shows under
/// "Actions" for a file of the type, and what runs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ServiceItem {
    /// Its name in the user's language.
    pub name: String,
    /// The `Exec` line, with its field codes.
    pub exec: String,
    /// The submenu it asks to be in (`X-KDE-Submenu`), else top level.
    pub submenu: Option<String>,
    /// Its icon's name, where it has one.
    pub icon: Option<String>,
}

/// The service menu items for a file of type `mime` (a folder: `inode/directory`), from the
/// `kio/servicemenus` folders of the data directories, in the user's language. Entries that name
/// a desktop they aren't shown in (`NotShowIn`) have this one's name in `desktop`.
pub fn servicemenus(
    mime: &str,
    dirs: &Dirs,
    locale: &str,
    desktop: Option<&str>,
) -> Vec<ServiceItem> {
    let mut items = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for dir in &dirs.data {
        let Ok(read) = std::fs::read_dir(dir.join("kio/servicemenus")) else {
            continue;
        };
        for entry in read.flatten() {
            let path = entry.path();
            if !path.is_file() || !seen.insert(path.clone()) {
                continue;
            }
            let Ok(text) = std::fs::read_to_string(&path) else {
                continue;
            };
            let ini = Ini::parse(&text);
            let Some(group) = ini.group("Desktop Entry") else {
                continue;
            };
            let types = group.get_list("MimeType", locale);
            let types = if types.is_empty() {
                group.get_list("ServiceTypes", locale)
            } else {
                types
            };
            let applies = types.iter().any(|t| {
                t == mime || t == "all/all" || t == "all/allfiles" && mime != "inode/directory"
            });
            if !applies || group.get_bool("Hidden", locale) == Some(true) {
                continue;
            }
            if let Some(desktop) = desktop
                && group
                    .get_list("NotShowIn", locale)
                    .iter()
                    .any(|d| d.eq_ignore_ascii_case(desktop))
            {
                continue;
            }
            let submenu = group.get("X-KDE-Submenu", locale).map(str::to_owned);
            for id in group.get_list("Actions", locale) {
                let Some(action) = ini.group(&format!("Desktop Action {id}")) else {
                    continue;
                };
                let (Some(name), Some(exec)) =
                    (action.get("Name", locale), action.get("Exec", locale))
                else {
                    continue;
                };
                items.push(ServiceItem {
                    name: name.trim().to_owned(),
                    exec: exec.to_owned(),
                    icon: action.get("Icon", locale).map(str::to_owned),
                    submenu: submenu.clone(),
                });
            }
        }
    }
    items
}

/// A script of GNOME Files' scripts folder (`~/.local/share/nautilus/scripts`), run with the
/// folder as its working directory and the selected names as its arguments.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Script {
    /// Its name as listed (the file name, without an extension).
    pub name: String,
    /// The script.
    pub path: PathBuf,
}

/// The scripts GNOME Files lists, from the user's data directory: executable files.
pub fn nautilus_scripts(dirs: &Dirs) -> Vec<Script> {
    let mut scripts = Vec::new();
    for dir in &dirs.data {
        let Ok(read) = std::fs::read_dir(dir.join("nautilus/scripts")) else {
            continue;
        };
        for entry in read.flatten() {
            let path = entry.path();
            if !path.is_file() {
                continue;
            }
            let Ok(meta) = std::fs::metadata(&path) else {
                continue;
            };
            if meta.permissions().mode() & 0o111 == 0 {
                continue;
            }
            let name = path
                .file_stem()
                .map_or_default(|s| s.to_string_lossy().into_owned());
            if !name.is_empty() {
                scripts.push(Script { name, path });
            }
        }
    }
    scripts.sort_by(|a, b| a.name.cmp(&b.name));
    scripts.dedup_by(|a, b| a.name == b.name);
    scripts
}

/// Runs a script ([`nautilus_scripts`]) on the names in `folder`: working directory `folder`,
/// the names as arguments, nothing shown for its output.
pub fn run_script(script: &Script, folder: &Path, names: &[String]) -> Result<(), OpenError> {
    let mut command = Command::new(&script.path);
    command.args(names).current_dir(folder);
    spawn_detached(&mut command).map_err(|source| OpenError::Spawn {
        app: script.name.clone(),
        source,
    })
}

/// Asks the desktop's file manager to show `path` selected
/// (`org.freedesktop.FileManager1.ShowItems`: GNOME Files, Dolphin, Thunar and the others answer
/// it). [`OpenError::Portal`] where none does.
pub fn show_in_file_manager(path: &Path) -> Result<(), OpenError> {
    use zbus::blocking::Proxy;
    let connection =
        zbus::blocking::Connection::session().map_err(|e| OpenError::Portal(e.to_string()))?;
    let proxy = Proxy::new(
        &connection,
        "org.freedesktop.FileManager1",
        "/org/freedesktop/FileManager1",
        "org.freedesktop.FileManager1",
    )
    .map_err(|e| OpenError::Portal(e.to_string()))?;
    let uris = vec![file_url(path)];
    let startup_id = String::new();
    proxy
        .call_method("ShowItems", &(uris, startup_id))
        .map_err(|e: zbus::Error| OpenError::Portal(e.to_string()))?;
    Ok(())
}

/// Promote an application to first choice, or remove only that application. Keep fallback
/// handlers in order so turning off Arke restores the user's previous file manager.
fn with_default(text: &str, mime: &str, id: &str, on: bool) -> String {
    let mut lines: Vec<&str> = text.lines().collect();
    let section = lines
        .iter()
        .position(|s| s.trim() == "[Default Applications]");
    let start = match section {
        Some(i) => i + 1,
        None if !on => return text.to_owned(),
        None => {
            lines.push("[Default Applications]");
            lines.len()
        }
    };
    let end = start
        + lines[start..]
            .iter()
            .position(|s| s.trim().starts_with('['))
            .unwrap_or(lines.len() - start);
    let entry = (start..end).find_map(|i| {
        let (name, value) = lines[i].split_once('=')?;
        (name.trim() == mime).then_some((i, value))
    });
    let (i, value) = entry.unwrap_or((end, ""));
    let ids = value.split(';').map(str::trim).filter(|s| !s.is_empty());
    if !on && !ids.clone().any(|s| s == id) {
        return text.to_owned();
    }
    let mut value = format!("{mime}=");
    for candidate in on.then_some(id).into_iter().chain(ids.filter(|s| *s != id)) {
        value.push_str(candidate);
        value.push(';');
    }
    if entry.is_some() {
        lines.remove(i);
    }
    if value.ends_with(';') {
        lines.insert(i, &value);
    }
    let mut output = lines.join("\n");
    output.push('\n');
    output
}

/// The user's `mimeapps.list` (`$XDG_CONFIG_HOME`, else `~/.config`).
pub fn user_mimeapps() -> Option<PathBuf> {
    let home = std::env::var_os("HOME").map(PathBuf::from)?;
    let config = std::env::var_os("XDG_CONFIG_HOME")
        .filter(|v| !v.is_empty())
        .map_or_else(|| home.join(".config"), PathBuf::from);
    Some(config.join("mimeapps.list"))
}

/// Adds or removes only `id` in the user's ordered defaults for `mime`.
pub fn set_default(mime: &str, id: &str, on: bool) -> std::io::Result<()> {
    use std::io::{ErrorKind, Write as _};
    let Some(path) = user_mimeapps() else {
        return Err(std::io::Error::other("no home folder"));
    };
    let (path, text) = match std::fs::canonicalize(&path) {
        Ok(existing) => {
            let text = std::fs::read_to_string(&existing)?;
            (existing, text)
        }
        Err(e) if e.kind() == ErrorKind::NotFound => (path, String::new()),
        Err(e) => return Err(e),
    };
    let next = with_default(&text, mime, id, on);
    if next == text {
        return Ok(());
    }
    let dir = path
        .parent()
        .ok_or_else(|| std::io::Error::other("mimeapps.list has no parent"))?;
    std::fs::create_dir_all(dir)?;
    let mut file = tempfile::NamedTempFile::new_in(dir)?;
    file.write_all(next.as_bytes())?;
    file.persist(path)?;
    Ok(())
}

#[cfg(test)]
mod cache_tests {
    use super::*;

    #[test]
    fn the_cache_lists_its_ids_in_order() {
        let cache = "text/plain=a.desktop;b.desktop;\ninode/directory=c.desktop\n";
        assert_eq!(
            cache_default(cache, "text/plain"),
            ["a.desktop", "b.desktop"]
        );
        assert!(cache_default(cache, "x/y").is_empty());
    }

    /// An id without its suffix finds `foo.desktop`; one with it finds the same file.
    #[test]
    fn an_id_finds_its_entry_with_or_without_the_suffix() {
        let dir = std::env::temp_dir().join(format!("arke-desktop-id-{}", std::process::id()));
        let applications = dir.join("applications");
        std::fs::create_dir_all(&applications).unwrap();
        std::fs::write(
            applications.join("foo.desktop"),
            "[Desktop Entry]\nType=Application\nName=Foo\nExec=foo %f\nMimeType=text/plain;\n",
        )
        .unwrap();
        let data = vec![dir.clone()];
        for id in ["foo", "foo.desktop"] {
            let found = application(id, &data, "en").unwrap();
            assert_eq!(found.file, applications.join("foo.desktop"));
            assert_eq!(found.id, "foo.desktop");
        }
        let dirs = Dirs {
            config: vec![],
            data,
        };
        let apps = applications_for("text/plain", &dirs, "en", 8);
        assert_eq!(apps.len(), 1, "{apps:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(test)]
mod defaults_tests {
    use super::*;

    #[test]
    fn a_default_is_set_in_place_or_removed() {
        let text = "[Added Associations]\ntext/plain=gedit.desktop;\n\n[Default Applications]\ntext/plain=gedit.desktop\ninode/directory=org.gnome.Nautilus.desktop;\n";
        let on = with_default(text, "inode/directory", "arke.desktop", true);
        assert!(
            on.contains("inode/directory=arke.desktop;org.gnome.Nautilus.desktop;\n"),
            "{on}"
        );
        assert_eq!(
            with_default(&on, "inode/directory", "arke.desktop", false),
            text
        );
        assert_eq!(
            with_default(text, "inode/directory", "arke.desktop", false),
            text
        );
        assert_eq!(
            with_default(&on, "inode/directory", "arke.desktop", true),
            on
        );
        let fresh = with_default("", "text/x-foo", "x.desktop", true);
        assert_eq!(fresh, "[Default Applications]\ntext/x-foo=x.desktop;\n");
    }
}

#[cfg(test)]
mod package_names {
    use super::*;

    /// A type's comment comes from its block in a database package, in the user's language.
    #[test]
    fn the_comment_is_found_in_a_package_block() {
        let dir = std::env::temp_dir().join(format!("arke-mime-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("mime/packages")).unwrap();
        std::fs::write(
            dir.join("mime/packages/freedesktop.org.xml"),
            "<mime-info><mime-type type=\"text/x-a\"><comment>A</comment><comment xml:lang=\"zh_CN\">甲</comment></mime-type><mime-type type=\"text/x-b\"><comment>B</comment></mime-type></mime-info>",
        )
        .unwrap();
        let data = vec![dir.clone()];
        assert_eq!(
            type_name("text/x-a", &data, "zh_CN.UTF-8").as_deref(),
            Some("甲")
        );
        assert_eq!(type_name("text/x-a", &data, "de").as_deref(), Some("A"));
        assert_eq!(type_name("text/x-b", &data, "zh_CN").as_deref(), Some("B"));
        assert_eq!(type_name("text/x-c", &data, "zh_CN"), None);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
