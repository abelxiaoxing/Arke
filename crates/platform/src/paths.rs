//! Where Arke keeps its files: the one place that reads the profile's environment variables and
//! adds Arke's folder. Profile paths are computed from the environment; the only file-system
//! lookup is the Windows portable-mode check below, once per process.
//!
//! The variables are read on every call, never cached, so a process started with the variables
//! pointing at a temp profile (the live checks and the crash log test do this) keeps all of its
//! files there. Callers that must stay out of the real profile in tests (`cfg!(test)`) check that
//! themselves.
//!
//! - **Windows**: **Roaming** (`%APPDATA%\\Arke`): what the user would want on another PC:
//!   settings, saved workspaces, the shelf, folder views, search history, trusted host keys.
//!   **Local** (`%LOCALAPPDATA%\\Arke`): what Arke rebuilds or that belongs to this PC: the log,
//!   the search index cache, thumbnails, downloaded updates, recycle bin usage records.
//!   **Temp** (`%TEMP%\\Arke`): downloads from remote places.
//! - **Linux**: the XDG base directories, each used for what it is for. **Config**
//!   (`$XDG_CONFIG_HOME/arke`, `~/.config/arke`): settings, saved workspaces, the shelf, folder
//!   views, trusted host keys. **State** (`$XDG_STATE_HOME/arke`, `~/.local/state/arke`): the log
//!   and the search history. **Data** (`$XDG_DATA_HOME/arke`, `~/.local/share/arke`): what Arke
//!   made and still depends on: downloaded updates. **Cache** (`$XDG_CACHE_HOME/arke`,
//!   `~/.cache/arke`): what is rebuilt when lost: the search index, the menu icons' pictures,
//!   thumbnails. Downloads from remote places go to the cache too (`arke/remote`), where Windows
//!   has them in the temp folder.
//!
//! **Portable mode** (#345, Windows): a `portable` or `portable.txt` file, or a `data` directory,
//! beside `arke.exe` redirects roaming and local files into that `data` directory. Linux
//! installations, including extracted tarballs, use XDG roots regardless of adjacent files.

use std::path::{Path, PathBuf};
#[cfg(windows)]
use std::sync::OnceLock;

/// The folder name under each root.
#[cfg(not(target_os = "linux"))]
pub const APP_DIR: &str = "Arke";
/// The folder name under each root (lowercase, as XDG folders are named).
#[cfg(target_os = "linux")]
pub const APP_DIR: &str = "arke";

#[cfg(not(target_os = "linux"))]
mod roots {
    use std::path::PathBuf;

    /// `%APPDATA%` itself (the roaming profile), for what lives outside Arke's folder, like the
    /// Start menu shortcuts.
    pub fn roaming_root() -> Option<PathBuf> {
        std::env::var_os("APPDATA").map(PathBuf::from)
    }

    /// `%LOCALAPPDATA%` itself, for what lives outside Arke's folder, like other programs'
    /// install folders.
    pub fn local_root() -> Option<PathBuf> {
        std::env::var_os("LOCALAPPDATA").map(PathBuf::from)
    }

    /// Windows has the one local folder for what belongs to this PC, whatever it is kept for.
    pub fn state_file(name: &str) -> Option<PathBuf> {
        super::local_file(name)
    }

    /// See [`state_file`]: the local folder here too.
    pub fn cache_file(name: &str) -> Option<PathBuf> {
        super::local_file(name)
    }

    /// `%TEMP%\\Arke\\remote`: where remote files are downloaded to. Always has a value (the
    /// temp folder falls back to the Windows folder).
    pub fn remote_cache_dir() -> PathBuf {
        std::env::temp_dir().join(super::APP_DIR).join("remote")
    }
}

/// Linux: the XDG base directories (XDG Base Directory Specification 0.8). Unset, empty and
/// relative base directories fall back to the conventional directory under the user's home.
#[cfg(target_os = "linux")]
mod roots {
    use std::path::PathBuf;

    /// `$XDG_DATA_HOME` (`~/.local/share`): user-specific data files.
    fn data_root() -> Option<PathBuf> {
        base("XDG_DATA_HOME", ".local/share")
    }

    /// `$XDG_CONFIG_HOME` (`~/.config`): user-specific configuration.
    fn config_root() -> Option<PathBuf> {
        base("XDG_CONFIG_HOME", ".config")
    }

    /// The base directory `variable` names, or `default` under the home folder.
    fn base(variable: &str, default: &str) -> Option<PathBuf> {
        std::env::var_os(variable)
            .map(PathBuf::from)
            .filter(|path| path.is_absolute())
            .or_else(|| {
                std::env::var_os("HOME")
                    .map(PathBuf::from)
                    .filter(|home| home.is_absolute())
                    .map(|home| home.join(default))
            })
    }

    /// `$XDG_CONFIG_HOME` itself, for what lives outside Arke's folder.
    pub fn roaming_root() -> Option<PathBuf> {
        config_root()
    }

    /// `$XDG_DATA_HOME` itself, for what lives outside Arke's folder.
    pub fn local_root() -> Option<PathBuf> {
        data_root()
    }

    /// `$XDG_STATE_HOME/arke/<name>` (`~/.local/state/arke`): what Arke notes about its use.
    pub fn state_file(name: &str) -> Option<PathBuf> {
        base("XDG_STATE_HOME", ".local/state").map(|root| root.join(super::APP_DIR).join(name))
    }

    /// `$XDG_CACHE_HOME/arke/<name>` (`~/.cache/arke`): what Arke rebuilds.
    pub fn cache_file(name: &str) -> Option<PathBuf> {
        base("XDG_CACHE_HOME", ".cache").map(|root| root.join(super::APP_DIR).join(name))
    }

    /// `$XDG_CACHE_HOME/arke/remote`: where remote files are downloaded to (had again from the
    /// server when lost). The temp folder when no home folder is known.
    pub fn remote_cache_dir() -> PathBuf {
        cache_file("remote")
            .unwrap_or_else(|| std::env::temp_dir().join(super::APP_DIR).join("remote"))
    }
}

/// The folder next to `arke.exe` that holds everything in portable mode.
pub const PORTABLE_DATA_DIR: &str = "data";

/// Names of the marker file that turns portable mode on without a `data` folder (the second for
/// a file Explorer shows without its extension).
const PORTABLE_MARKERS: [&str; 2] = ["portable", "portable.txt"];

/// The `data` folder next to `arke.exe` when this copy is portable, `None` otherwise. Found on
/// the first call.
pub fn portable_dir() -> Option<&'static Path> {
    #[cfg(not(windows))]
    {
        None
    }
    #[cfg(windows)]
    {
        static PORTABLE: OnceLock<Option<PathBuf>> = OnceLock::new();
        PORTABLE
            .get_or_init(|| {
                let exe = std::env::current_exe().ok()?;
                detect_portable(exe.parent()?)
            })
            .as_deref()
    }
}

/// Whether this copy of Arke keeps its files next to its exe.
pub fn is_portable() -> bool {
    portable_dir().is_some()
}

/// `exe_dir\data` when `exe_dir` has a `data` folder or a `portable` marker file.
pub fn detect_portable(exe_dir: &Path) -> Option<PathBuf> {
    let data = exe_dir.join(PORTABLE_DATA_DIR);
    let marked = data.is_dir() || PORTABLE_MARKERS.iter().any(|m| exe_dir.join(m).is_file());
    marked.then_some(data)
}

/// Arke's settings folder in the roaming profile (Windows), XDG config (Linux), or portable data.
pub fn roaming_dir() -> Option<PathBuf> {
    roaming_dir_in(portable_dir())
}

/// Arke's local data folder in the local profile (Windows), XDG data (Linux), or portable data.
pub fn local_dir() -> Option<PathBuf> {
    local_dir_in(portable_dir())
}

fn roaming_dir_in(portable: Option<&Path>) -> Option<PathBuf> {
    match portable {
        Some(data) => Some(data.to_path_buf()),
        None => roaming_root().map(|root| root.join(APP_DIR)),
    }
}

fn local_dir_in(portable: Option<&Path>) -> Option<PathBuf> {
    match portable {
        Some(data) => Some(data.to_path_buf()),
        None => local_root().map(|root| root.join(APP_DIR)),
    }
}

/// `%APPDATA%\Arke\<name>`: a file next to the settings.
pub fn roaming_file(name: &str) -> Option<PathBuf> {
    roaming_dir().map(|dir| dir.join(name))
}

/// `%LOCALAPPDATA%\Arke\<name>`.
pub fn local_file(name: &str) -> Option<PathBuf> {
    local_dir().map(|dir| dir.join(name))
}

pub use roots::{cache_file, local_root, remote_cache_dir, roaming_root, state_file};

/// `%APPDATA%\\Arke\\settings.json`, `$XDG_CONFIG_HOME/arke/settings.json`.
pub fn settings_file() -> Option<PathBuf> {
    roaming_file("settings.json")
}

/// `%APPDATA%\\Arke\\known_hosts`: the SFTP host keys the user trusted.
pub fn known_hosts_file() -> Option<PathBuf> {
    roaming_file("known_hosts")
}

/// The log: `%LOCALAPPDATA%\\Arke\\arke.log`, `$XDG_STATE_HOME/arke/arke.log`.
pub fn log_file() -> Option<PathBuf> {
    state_file("arke.log")
}

/// The search history: `%APPDATA%\\Arke\\search_history.json` (Windows keeps it, as before, next
/// to the settings), `$XDG_STATE_HOME/arke/search_history.json` on Linux, where a history is
/// state by the XDG convention.
pub fn search_history_file() -> Option<PathBuf> {
    if cfg!(target_os = "linux") {
        state_file("search_history.json")
    } else {
        roaming_file("search_history.json")
    }
}

/// The search index kept between runs: `%LOCALAPPDATA%\\Arke\\index.bin`,
/// `$XDG_CACHE_HOME/arke/index.bin`.
pub fn index_cache_file() -> Option<PathBuf> {
    cache_file("index.bin")
}

/// The pinned menu commands' pictures: `%LOCALAPPDATA%\\Arke\\menu-icons.bin`,
/// `$XDG_CACHE_HOME/arke/menu-icons.bin`.
pub fn menu_icons_file() -> Option<PathBuf> {
    cache_file("menu-icons.bin")
}

/// The thumbnail disk cache: `%LOCALAPPDATA%\\Arke\\thumbs`, `$XDG_CACHE_HOME/arke/thumbs`.
pub fn thumbs_dir() -> Option<PathBuf> {
    cache_file("thumbs")
}

/// Downloaded updates: `%LOCALAPPDATA%\\Arke\\updates`, `$XDG_DATA_HOME/arke/updates`.
pub fn updates_dir() -> Option<PathBuf> {
    local_file("updates")
}

/// The recycle bin usage records (Windows): `%LOCALAPPDATA%\\Arke\\bin-usage`.
#[cfg(windows)]
pub(crate) fn bin_usage_dir() -> Option<PathBuf> {
    local_file("bin-usage")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The files sit under the right root, with the names other code and the uninstaller know.
    /// Nothing is written, and the assertions hold for any value of the variables, so no test
    /// changes the process's environment.
    #[test]
    fn files_sit_under_their_roots() {
        if let Some(dir) = roaming_dir() {
            let name = if is_portable() {
                PORTABLE_DATA_DIR
            } else {
                APP_DIR
            };
            assert_eq!(dir.file_name(), Some(name.as_ref()));
            assert_eq!(settings_file(), Some(dir.join("settings.json")));
            assert_eq!(known_hosts_file(), Some(dir.join("known_hosts")));
            assert_eq!(roaming_file("shelf.json"), Some(dir.join("shelf.json")));
        } else {
            assert_eq!(settings_file(), None);
        }
        if let Some(dir) = local_dir() {
            assert_eq!(updates_dir(), Some(dir.join("updates")));
        } else {
            assert_eq!(updates_dir(), None);
        }
    }

    /// Portable mode is a `data` folder or a marker file next to the exe; nothing is created.
    #[test]
    fn portable_is_a_data_folder_or_a_marker_next_to_the_exe() {
        let exe_dir = tempfile::tempdir().unwrap();
        let dir = exe_dir.path();
        assert_eq!(detect_portable(dir), None, "a plain folder");
        // A marker file turns it on without the folder, which is not made here.
        std::fs::write(dir.join("portable"), "").unwrap();
        assert_eq!(detect_portable(dir), Some(dir.join("data")));
        assert!(!dir.join("data").exists());
        std::fs::remove_file(dir.join("portable")).unwrap();
        std::fs::write(dir.join("portable.txt"), "").unwrap();
        assert_eq!(detect_portable(dir), Some(dir.join("data")));
        std::fs::remove_file(dir.join("portable.txt")).unwrap();
        // So does the folder; a file named like it does not.
        std::fs::create_dir(dir.join("data")).unwrap();
        assert_eq!(detect_portable(dir), Some(dir.join("data")));
        // A folder named like the marker is not the marker file.
        let other = tempfile::tempdir().unwrap();
        std::fs::create_dir(other.path().join("portable")).unwrap();
        assert_eq!(detect_portable(other.path()), None);
    }

    /// Both roots become the one `data` folder, whatever the variables say.
    #[test]
    fn portable_replaces_both_roots() {
        let data = Path::new(r"D:\tool\data");
        assert_eq!(roaming_dir_in(Some(data)), Some(data.to_path_buf()));
        assert_eq!(local_dir_in(Some(data)), Some(data.to_path_buf()));
        assert_eq!(
            roaming_dir_in(None),
            roaming_root().map(|r| r.join(APP_DIR))
        );
        assert_eq!(local_dir_in(None), local_root().map(|r| r.join(APP_DIR)));
    }

    /// The recycle bin usage records are where the code that reads them finds them (Windows).
    #[cfg(windows)]
    #[test]
    fn bin_usage_records_sit_in_the_local_folder() {
        assert_eq!(
            bin_usage_dir(),
            local_dir().map(|dir| dir.join("bin-usage"))
        );
    }

    /// Set the XDG roots only in a child, never in the multithreaded test runner. The archive
    /// distribution, like a system installation, uses distinct profile roots, not portable data.
    #[cfg(target_os = "linux")]
    #[test]
    fn files_sit_under_the_root_of_their_use() {
        const CHILD: &str = "ARKE_PATHS_TEST_ROOT";
        if let Some(root) = std::env::var_os(CHILD) {
            let root = PathBuf::from(root);
            for (file, relative) in [
                (settings_file(), "config/arke/settings.json"),
                (known_hosts_file(), "config/arke/known_hosts"),
                (search_history_file(), "state/arke/search_history.json"),
                (log_file(), "state/arke/arke.log"),
                (index_cache_file(), "cache/arke/index.bin"),
                (menu_icons_file(), "cache/arke/menu-icons.bin"),
                (thumbs_dir(), "cache/arke/thumbs"),
                (Some(remote_cache_dir()), "cache/arke/remote"),
                (updates_dir(), "data/arke/updates"),
            ] {
                assert_eq!(file, Some(root.join(relative)));
            }
            assert!(!is_portable());
            return;
        }
        let profile = tempfile::tempdir().unwrap();
        let root = profile.path();
        let child = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "paths::tests::files_sit_under_the_root_of_their_use",
            ])
            .env(CHILD, root)
            .env("HOME", root.join("home"))
            .env("XDG_CONFIG_HOME", root.join("config"))
            .env("XDG_STATE_HOME", root.join("state"))
            .env("XDG_CACHE_HOME", root.join("cache"))
            .env("XDG_DATA_HOME", root.join("data"))
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&child.stdout);
        assert!(
            child.status.success() && stdout.contains("1 passed"),
            "{stdout} {}",
            String::from_utf8_lossy(&child.stderr)
        );
    }

    #[cfg(windows)]
    #[test]
    fn local_files_and_roaming_history_keep_their_windows_locations() {
        let local = local_dir();
        for (file, name) in [
            (log_file(), "arke.log"),
            (thumbs_dir(), "thumbs"),
            (index_cache_file(), "index.bin"),
            (menu_icons_file(), "menu-icons.bin"),
        ] {
            assert_eq!(file, local.as_ref().map(|dir| dir.join(name)));
        }
        assert_eq!(search_history_file(), roaming_file("search_history.json"));
    }

    #[test]
    fn remote_downloads_go_beside_the_temp_folder() {
        let dir = remote_cache_dir();
        assert!(
            dir.ends_with(r"Arke\remote") || dir.ends_with("arke/remote"),
            "{}",
            dir.display()
        );
    }
}
