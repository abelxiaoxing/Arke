//! "More options" on Linux: what the desktop offers for the file besides opening it, in the shape
//! of the Windows context menu the app already draws. Linux has no context menu every program
//! adds to; what there is, and what Dolphin and GNOME Files show, is:
//!
//! - the applications' actions that take the selected item, but not their ordinary launch
//!   commands (those belong in "Open with");
//! - KDE's service menus (`kio/servicemenus`), the "Actions" of Dolphin;
//! - the scripts of GNOME Files' scripts folder, under "Scripts".
//!
//! Each reading is a session whose items run by number ([`Shell::shell_menu`],
//! [`Shell::invoke_shell_menu`]); nothing of it is kept past the menu.

use std::collections::HashMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::LazyLock;
use std::sync::atomic::{AtomicU64, Ordering};

use arke_platform::linux::desktop::{self, Dirs, Target};
use arke_platform::types::{ShellMenu, ShellMenuEntry};
use rust_i18n::t;

use crate::explorer::OpenWithApp;
use crate::shell::ShellError;
use crate::shell_prompts::AppChoice;

/// Applications listed at most.
const MOST_APPS: usize = 8;

/// What an item runs.
struct Runnable {
    program: OsString,
    args: Vec<OsString>,
    dir: Option<PathBuf>,
    /// A script: run from `dir` with the names in it.
    script: Option<(PathBuf, Vec<String>)>,
}

static MENUS: LazyLock<parking_lot::Mutex<HashMap<u64, Vec<Runnable>>>> =
    LazyLock::new(|| parking_lot::Mutex::new(HashMap::new()));
static NEXT_SESSION: AtomicU64 = AtomicU64::new(1);

/// The reading for `paths` (`background`: the one folder's empty-space menu).
pub(super) fn read(paths: &[PathBuf], background: bool) -> ShellMenu {
    let dirs = Dirs::from_env();
    let locale = arke_platform::linux::locale::desktop_locale();
    let session = NEXT_SESSION.fetch_add(1, Ordering::Relaxed);
    let Some(path) = paths.first() else {
        return empty(session);
    };
    let is_dir = background || path.is_dir();
    let name = path
        .file_name()
        .map_or_default(|n| n.to_string_lossy().into_owned());
    let mime = if is_dir {
        "inode/directory".to_owned()
    } else {
        desktop::mime_type_of(&name, &dirs.data)
    };
    let targets = [Target::File(path.clone())];
    let mut menu = Building::default();
    applications(&mut menu, &mime, &dirs, &locale, &targets);
    let desktop_name = std::env::var("XDG_CURRENT_DESKTOP").ok();
    let desktop_name = desktop_name.as_deref().and_then(|d| d.split(':').next());
    let services = desktop::servicemenus(&mime, &dirs, &locale, desktop_name);
    let scripts = desktop::nautilus_scripts(&dirs);
    if !services.is_empty() || !scripts.is_empty() {
        if !menu.entries.is_empty() {
            menu.entries.push(ShellMenuEntry::Separator);
        }
        service_items(&mut menu, services, &targets);
        script_items(&mut menu, scripts, path, is_dir, &name);
    }
    if menu.entries.is_empty() {
        return empty(session);
    }
    MENUS.lock().insert(session, menu.runnables);
    ShellMenu {
        session,
        entries: menu.entries,
        partial: false,
        filling: Vec::new(),
    }
}

/// A menu being made: the entries, and what each one's number runs.
#[derive(Default)]
struct Building {
    entries: Vec<ShellMenuEntry>,
    runnables: Vec<Runnable>,
}

impl Building {
    /// Adds a command; its number is its place in `runnables`.
    fn add(&mut self, label: &str, runnable: Option<Runnable>) -> ShellMenuEntry {
        let id = self.runnables.len() as u32;
        let enabled = runnable.is_some();
        self.runnables
            .push(runnable.unwrap_or_else(Runnable::nothing));
        ShellMenuEntry::Item {
            id,
            verb: None,
            label: label.to_owned(),
            access: None,
            enabled,
            checked: false,
            default: false,
            icon: None,
        }
    }

    fn submenu(&mut self, label: String, children: Vec<ShellMenuEntry>) {
        if !children.is_empty() {
            self.entries.push(ShellMenuEntry::Submenu {
                label,
                access: None,
                enabled: true,
                icon: None,
                children,
                lazy: None,
            });
        }
    }
}

/// Additional actions for these targets. A MIME association by itself isn't a context action.
fn applications(menu: &mut Building, mime: &str, dirs: &Dirs, locale: &str, targets: &[Target]) {
    let apps = desktop::applications_for(mime, dirs, locale, MOST_APPS);
    for (index, app) in apps.into_iter().enumerate() {
        let mut rows: Vec<ShellMenuEntry> = Vec::new();
        // Compare expanded commands, not translated names: desktop entries can also advertise
        // their normal opener as an action. Most applications have no file actions to compare.
        let opener = std::cell::LazyCell::new(|| app.command(targets).ok());
        for action in app.actions() {
            let Ok(command) = app.action_command(&action, targets) else {
                continue;
            };
            if opener.as_ref().is_some_and(|open| {
                open.get_program() == command.get_program()
                    && open.get_args().eq(command.get_args())
            }) {
                continue;
            }
            rows.push(menu.add(&action.name, Some(Runnable::of(command))));
        }
        if index == 0 {
            menu.entries.extend(rows);
        } else {
            menu.submenu(app.name, rows);
        }
    }
}

/// The service menu items, each under the submenu it asks for, else at the top.
fn service_items(menu: &mut Building, services: Vec<desktop::ServiceItem>, targets: &[Target]) {
    let mut top: Vec<ShellMenuEntry> = Vec::new();
    let mut groups: Vec<(String, Vec<ShellMenuEntry>)> = Vec::new();
    for service in services {
        let runnable =
            desktop::expand_exec(&service.exec, &service.name, Path::new(""), None, targets)
                .ok()
                .map(Runnable::of);
        let row = menu.add(&service.name, runnable);
        match &service.submenu {
            None => top.push(row),
            Some(label) => match groups.iter_mut().find(|(l, _)| l == label) {
                Some((_, rows)) => rows.push(row),
                None => groups.push((label.clone(), vec![row])),
            },
        }
    }
    menu.entries.extend(top);
    for (label, rows) in groups {
        menu.submenu(label, rows);
    }
}

/// The scripts folder, under "Scripts": a script runs from the folder with the names in it.
fn script_items(
    menu: &mut Building,
    scripts: Vec<desktop::Script>,
    path: &Path,
    is_dir: bool,
    name: &str,
) {
    let folder = if is_dir {
        path.to_path_buf()
    } else {
        path.parent()
            .map_or_else(|| PathBuf::from("."), Path::to_path_buf)
    };
    let rows: Vec<ShellMenuEntry> = scripts
        .into_iter()
        .map(|script| {
            let names = vec![name.to_owned()];
            menu.add(
                &script.name,
                Some(Runnable {
                    program: OsString::new(),
                    args: Vec::new(),
                    dir: Some(folder.clone()),
                    script: Some((script.path, names)),
                }),
            )
        })
        .collect();
    menu.submenu(t!("menu.scripts").into_owned(), rows);
}

/// Runs entry `id` of the session, then forgets the session.
pub(super) fn invoke(session: u64, id: u32) -> Result<(), ShellError> {
    let runnables = MENUS.lock().remove(&session);
    let Some(runnable) =
        runnables.and_then(|mut r| (r.len() > id as usize).then(|| r.swap_remove(id as usize)))
    else {
        return Err(ShellError::Unsupported);
    };
    let mut command = if let Some((path, names)) = &runnable.script {
        let mut command = Command::new(path);
        command
            .args(names)
            .current_dir(runnable.dir.clone().unwrap_or_else(|| PathBuf::from(".")));
        command
    } else {
        let mut command = Command::new(&runnable.program);
        command.args(&runnable.args);
        if let Some(dir) = &runnable.dir {
            command.current_dir(dir);
        }
        command
    };
    arke_platform::linux::desktop::spawn_detached(&mut command).map_err(ShellError::Io)
}

/// Forgets the session when the menu closes without a choice.
pub(super) fn release(session: u64) {
    MENUS.lock().remove(&session);
}

impl Runnable {
    fn of(command: Command) -> Self {
        Self {
            program: command.get_program().to_owned(),
            args: command.get_args().map(std::ffi::OsString::from).collect(),
            dir: command.get_current_dir().map(Path::to_path_buf),
            script: None,
        }
    }

    const fn nothing() -> Self {
        Self {
            program: OsString::new(),
            args: Vec::new(),
            dir: None,
            script: None,
        }
    }

    fn is_nothing(&self) -> bool {
        self.program.is_empty() && self.script.is_none()
    }
}

fn empty(session: u64) -> ShellMenu {
    ShellMenu {
        session,
        entries: Vec::new(),
        partial: false,
        filling: Vec::new(),
    }
}

/// The file's MIME type as the desktop names it (a folder: `inode/directory`).
pub(super) fn mime_of(path: &Path) -> String {
    mime_in(path, &Dirs::from_env())
}

fn mime_in(path: &Path, dirs: &Dirs) -> String {
    if path.is_dir() {
        "inode/directory".to_owned()
    } else {
        desktop::mime_type_of(
            &path
                .file_name()
                .map_or_default(|n| n.to_string_lossy().into_owned()),
            &dirs.data,
        )
    }
}

/// The type's name for a sentence: what the desktop calls it, else the type itself.
pub(super) fn kind_name(path: &Path) -> String {
    let dirs = Dirs::from_env();
    let mime = mime_in(path, &dirs);
    desktop::type_name(
        &mime,
        &dirs.data,
        &arke_platform::linux::locale::desktop_locale(),
    )
    .unwrap_or(mime)
}

/// The applications that open `path`, for the menu's "open with" rows: the desktop's, best first,
/// each with the command line that opens the file. The `OpenWithApp`s carry the file in their
/// arguments (the rows are made for one selection).
pub(super) fn open_with(path: &Path) -> Vec<OpenWithApp> {
    let dirs = Dirs::from_env();
    let locale = arke_platform::linux::locale::desktop_locale();
    let target = [Target::File(path.to_owned())];
    desktop::applications_for(&mime_in(path, &dirs), &dirs, &locale, MOST_APPS)
        .into_iter()
        .filter_map(|app| open_row(app, &target))
        .collect()
}

/// Rows for an explicit choice, where a user can pick an unassociated application too.
pub(super) fn choose_with(path: &Path) -> Vec<(OpenWithApp, AppChoice)> {
    let dirs = Dirs::from_env();
    let locale = arke_platform::linux::locale::desktop_locale();
    let target = [Target::File(path.to_owned())];
    desktop::chooser_applications(&mime_in(path, &dirs), &dirs, &locale)
        .into_iter()
        .filter_map(|candidate| {
            let row = open_row(candidate.app, &target)?;
            let choice = AppChoice {
                name: row.name.clone(),
                id: row.id.clone()?,
                program: row.exe.file_name()?.to_string_lossy().into_owned(),
                recommended: candidate.recommended,
                is_default: candidate.is_default,
            };
            Some((row, choice))
        })
        .collect()
}

fn open_row(app: desktop::Application, target: &[Target]) -> Option<OpenWithApp> {
    let command = app.command(target).ok()?;
    Some(OpenWithApp {
        name: app.name,
        id: Some(app.id),
        exe: PathBuf::from(command.get_program()),
        args: command.get_args().map(OsString::from).collect(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_explicit_chooser_offers_unassociated_file_commands() {
        if !super::super::pipe::private_session(
            module_path!(),
            "only_the_explicit_chooser_offers_unassociated_file_commands",
        ) {
            return;
        }
        let profile = PathBuf::from(std::env::var_os("XDG_DATA_HOME").unwrap());
        let apps = profile.join("applications");
        std::fs::create_dir(&apps).unwrap();
        std::fs::write(
            apps.join("mimeapps.list"),
            "[Removed Associations]\ntext/markdown=removed.desktop;\n\
             [Default Applications]\ntext/markdown=reader;\n",
        )
        .unwrap();
        for (id, body) in [
            ("reader", "Exec=/bin/true %U"),
            ("editor", "MimeType=application/x-editor-workspace;\nExec=/bin/true --view %F"),
            ("editor-url", "NoDisplay=true\nMimeType=x-scheme-handler/editor;\nExec=/bin/true --open-url %U"),
            ("scheme-only", "MimeType=x-scheme-handler/example;\nExec=/bin/true %U"),
            ("removed", "Exec=/bin/true %f"),
            ("no-file", "Exec=/bin/true"),
            ("literal-code", "Exec=/bin/true --format=%%F"),
            ("hidden", "NoDisplay=true\nExec=/bin/true %f"),
            ("terminal", "Terminal=true\nExec=/bin/true %f"),
            ("dbus-only", "DBusActivatable=true"),
        ] {
            std::fs::write(
                apps.join(format!("{id}.desktop")),
                format!("[Desktop Entry]\nType=Application\nName={id}\n{body}\n"),
            )
            .unwrap();
        }
        let path = profile.join("meeting notes.md");
        let shortcuts: Vec<_> = open_with(&path).into_iter().map(|app| app.name).collect();
        assert_eq!(shortcuts, ["reader"]);
        let rows = choose_with(&path);
        let [(reader, associated), (editor, other)] = rows.as_slice() else {
            panic!("expected the associated reader followed by the installed editor");
        };
        assert_eq!(reader.id.as_deref(), Some("reader.desktop"));
        assert_eq!(associated.id, "reader.desktop");
        assert!(associated.is_default && associated.recommended);
        assert_eq!(reader.args.len(), 1);
        assert!(reader.args[0].to_string_lossy().ends_with("/meeting%20notes.md"));
        assert_eq!(other.name, "editor");
        assert_eq!(other.id, "editor.desktop");
        assert_eq!(other.program, "true");
        assert!(!other.is_default && !other.recommended);
        let unknown = profile.join("unassociated.unknownext");
        assert!(open_with(&unknown).is_empty());
        let unassociated = choose_with(&unknown);
        assert!(unassociated.iter().any(|(_, row)| row.id == "editor.desktop"));
        assert!(unassociated.iter().all(|(_, row)| !row.is_default && !row.recommended));
        assert_eq!(editor.name, "editor");
        assert_eq!(editor.exe, Path::new("/bin/true"));
        assert_eq!(
            editor.args,
            [std::ffi::OsString::from("--view"), path.into_os_string()]
        );
    }

    #[test]
    fn folder_launchers_stay_in_open_with_not_more_options() {
        if !super::super::pipe::private_session(
            module_path!(),
            "folder_launchers_stay_in_open_with_not_more_options",
        ) {
            return;
        }
        let profile = PathBuf::from(std::env::var_os("XDG_DATA_HOME").unwrap());
        let apps = profile.join("applications");
        std::fs::create_dir(&apps).unwrap();
        std::fs::write(
            profile.join("mimeapps.list"),
            "[Default Applications]\ninode/directory=files.desktop;viewer.desktop;\n",
        )
        .unwrap();
        std::fs::write(
            apps.join("files.desktop"),
            "[Desktop Entry]\nType=Application\nName=Files\nMimeType=inode/directory;\n\
             Exec=fixture-files --new-window %U\nActions=Window;Browse;\n\
             [Desktop Action Window]\nName=New Window\nExec=fixture-files --new-window\n\
             [Desktop Action Browse]\nName=Browse\nExec=fixture-files --new-window %u\n",
        )
        .unwrap();
        std::fs::write(
            apps.join("viewer.desktop"),
            "[Desktop Entry]\nType=Application\nName=Viewer\nMimeType=inode/directory;\nExec=viewer %f\n",
        )
        .unwrap();
        let folder = profile.join("Selected folder");
        std::fs::create_dir(&folder).unwrap();
        for background in [false, true] {
            let menu = read(std::slice::from_ref(&folder), background);
            assert!(menu.entries.is_empty(), "{:?}", menu.entries);
            release(menu.session);
        }
        let openers: Vec<_> = open_with(&folder).into_iter().map(|app| app.name).collect();
        assert_eq!(openers, ["Files", "Viewer"]);
    }
}
