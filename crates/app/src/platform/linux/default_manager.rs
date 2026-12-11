//! "Open folders in Arke" on Linux: Arke is the desktop's default file manager, as the system
//! settings of GNOME and KDE make one. The default for `inode/directory` (folders) and for
//! `file:` URLs becomes `arke.desktop` in the user's `mimeapps.list`; the entry is written to
//! `~/.local/share/applications` with the path of this Arke in its `Exec`, and its icons to
//! `~/.local/share/icons/hicolor`. A folder opened anywhere then starts Arke (a window of its
//! own, or a tab in a running resident). Turning it off removes only Arke from the defaults
//! and an entry Arke created, not a distribution's or the user's own entry.
//!
//! Nothing of this is the desktop's "Default applications" page's own write: that page edits
//! the same `mimeapps.list`, so the two agree.

use std::path::{Path, PathBuf};

use crate::settings::SettingsStore;

const DESKTOP_ID: &str = "arke.desktop";
const TYPES: [&str; 2] = ["inode/directory", "x-scheme-handler/file"];
const MANAGED: &str = "[Desktop Entry]\nX-Arke-Managed=true\n";

fn registration_effect(
    current: bool,
    wanted: bool,
    result: Result<(), String>,
) -> Option<(Option<String>, bool)> {
    if current != wanted {
        return None;
    }
    let error = result.err();
    Some((error.clone(), wanted && error.is_some()))
}

/// Keeps the registration in step with the setting, now and as it changes.
pub(crate) fn follow_registration(
    store: &gpui::Entity<SettingsStore>,
    _resident: bool,
    cx: &mut gpui::App,
) {
    #[cfg(not(test))]
    {
        let (requests, rx) = flume::unbounded();
        let (results_tx, results_rx) = flume::unbounded::<(bool, Result<(), String>)>();
        let weak = store.downgrade();
        cx.spawn(async move |cx| {
            while let Ok((wanted, result)) = results_rx.recv_async().await {
                let _ = weak.update(cx, |store, cx| {
                    let Some((error, failed_to_enable)) = registration_effect(
                        store.settings.open_folders_in_arke,
                        wanted,
                        result,
                    ) else {
                        return;
                    };
                    store.default_manager_error = error;
                    if failed_to_enable {
                        store.update(|settings| settings.open_folders_in_arke = false, cx);
                    } else {
                        cx.notify();
                    }
                });
            }
        })
        .detach();
        crate::platform::spawn_thread("default-manager", move || {
            while let Ok(mut wanted) = rx.recv() {
                while let Ok(newer) = rx.try_recv() {
                    wanted = newer;
                }
                let result = set(wanted).map_err(|error| error.to_string());
                let _ = results_tx.send((wanted, result));
            }
        });
        let mut applied: Option<bool> = None;
        let mut follow = move |store: &SettingsStore| {
            if !store.loaded {
                return;
            }
            let wanted = store.settings.open_folders_in_arke;
            if applied.replace(wanted) != Some(wanted) {
                let _ = requests.send(wanted);
            }
        };
        follow(store.read(cx));
        cx.observe(store, move |store, cx| follow(store.read(cx)))
            .detach();
    }
    #[cfg(test)]
    let _ = (store, cx);
}

/// A test binary never changes the desktop registration of the account running it.
pub(crate) fn registration_allowed() -> bool {
    !cfg!(test)
}

/// Registers (`on`) or undoes it. What can't be written is the error.
pub(crate) fn set(on: bool) -> std::io::Result<()> {
    if !registration_allowed() {
        return Err(std::io::ErrorKind::PermissionDenied.into());
    }
    let Some(home) = dirs() else {
        return Err(std::io::Error::other("no home folder"));
    };
    let entry = home.data.join("applications").join(DESKTOP_ID);
    let changed = update_entry(&entry, on)?;
    if changed && on {
        write_icons(&home.data)?;
    }
    set_defaults(on)?;
    if !changed {
        return Ok(());
    }
    // Refresh the desktop's cache only after creating or removing a managed entry.
    if let Some(applications) = entry.parent() {
        let _ = std::process::Command::new("update-desktop-database")
            .arg(applications)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status();
    }
    Ok(())
}

struct Dirs {
    data: PathBuf,
}

fn folder(variable: &str) -> Option<PathBuf> {
    std::env::var_os(variable)
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
}

fn dirs() -> Option<Dirs> {
    let home = std::env::var_os("HOME").map(PathBuf::from)?;
    let data = folder("XDG_DATA_HOME").unwrap_or_else(|| home.join(".local/share"));
    Some(Dirs { data })
}

fn set_defaults(on: bool) -> std::io::Result<()> {
    for kind in TYPES {
        arke_platform::linux::desktop::set_default(kind, DESKTOP_ID, on)?;
    }
    Ok(())
}

fn update_entry(path: &Path, on: bool) -> std::io::Result<bool> {
    use std::io::{ErrorKind, Write as _};
    let existing = match std::fs::symlink_metadata(path) {
        Ok(meta) if meta.is_file() => Some(std::fs::read(path)?),
        Ok(_) => return Ok(false),
        Err(e) if e.kind() == ErrorKind::NotFound => None,
        Err(e) => return Err(e),
    };
    if existing
        .as_ref()
        .is_some_and(|b| !b.starts_with(MANAGED.as_bytes()))
    {
        return Ok(false);
    }
    if !on {
        if existing.is_some() {
            std::fs::remove_file(path)?;
        }
        return Ok(existing.is_some());
    }
    let exe = super::autostart::quote_executable(&super::autostart::launcher()?)?;
    let text = format!(
        "{MANAGED}Type=Application\nName=Arke\nGenericName=File Manager\nExec={exe} %F\nIcon=arke\nTerminal=false\nStartupWMClass=arke\nCategories=System;FileTools;FileManager;\nMimeType=inode/directory;\n"
    );
    if existing.as_deref() == Some(text.as_bytes()) {
        return Ok(false);
    }
    let dir = path
        .parent()
        .ok_or_else(|| std::io::Error::other("desktop entry has no parent"))?;
    std::fs::create_dir_all(dir)?;
    let mut file = tempfile::NamedTempFile::new_in(dir)?;
    file.write_all(text.as_bytes())?;
    if existing.is_some() {
        file.persist(path)?;
    } else {
        file.persist_noclobber(path)?;
    }
    Ok(true)
}

fn write_icons(data: &Path) -> std::io::Result<()> {
    for (size, png) in [
        (
            32,
            include_bytes!("../../../assets/brand/arke-32.png").as_slice(),
        ),
        (
            96,
            include_bytes!("../../../assets/brand/arke-96.png").as_slice(),
        ),
    ] {
        let dir = data.join(format!("icons/hicolor/{size}x{size}/apps"));
        std::fs::create_dir_all(&dir)?;
        match std::fs::File::create_new(dir.join("arke.png")) {
            Ok(mut file) => std::io::Write::write_all(&mut file, png)?,
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => (),
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

/// Whether Arke is the default for folders now, and what the file says (read only).
pub(crate) fn describe_registration() -> Vec<String> {
    if !registration_allowed() {
        return Vec::new();
    }
    let Some(home) = dirs() else {
        return Vec::new();
    };
    let Some(mimeapps) = arke_platform::linux::desktop::user_mimeapps() else {
        return Vec::new();
    };
    let text = std::fs::read_to_string(mimeapps).unwrap_or_default();
    let lines: Vec<String> = text
        .lines()
        .filter(|line| TYPES.iter().any(|t| line.starts_with(&format!("{t}="))))
        .map(|line| format!("- {line}"))
        .collect();
    let entry = home.data.join("applications").join(DESKTOP_ID);
    let mut lines = lines;
    lines.push(format!(
        "- {} in the user's applications folder",
        if entry.is_file() {
            "arke.desktop is"
        } else {
            "no arke.desktop"
        }
    ));
    lines
}

/// `arke --restore-explorer`: undoes the registration and turns the setting off. Returns whether
/// everything worked.
pub(crate) fn restore_cli() -> bool {
    if !registration_allowed() {
        return false;
    }
    let restored = set(false).is_ok();
    let setting = crate::settings::default_path()
        .is_none_or(|path| crate::settings::turn_off_takeover(&path));
    restored && setting
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_user_installed_entry_is_neither_rewritten_nor_removed() {
        let root = tempfile::tempdir().unwrap();
        let entry = root.path().join(DESKTOP_ID);
        let custom = "[Desktop Entry]\nName=My Arke\nExec=/custom/arke %F\n";
        std::fs::write(&entry, custom).unwrap();
        assert!(!update_entry(&entry, true).unwrap());
        assert!(!update_entry(&entry, false).unwrap());
        assert_eq!(std::fs::read_to_string(entry).unwrap(), custom);
    }

    #[test]
    fn stale_registration_result_is_ignored() {
        assert_eq!(
            registration_effect(true, false, Err("old".into())),
            None
        );
    }

    #[test]
    fn failed_enable_turns_the_setting_back_off() {
        assert_eq!(
            registration_effect(true, true, Err("permission denied".into())),
            Some((Some("permission denied".into()), true))
        );
        assert_eq!(registration_effect(false, false, Ok(())), Some((None, false)));
    }
}
