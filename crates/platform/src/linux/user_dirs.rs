//! The folders the desktop made for the user's files (`xdg-user-dirs`): Desktop, Downloads,
//! Documents, Pictures, Music, Videos, Templates. Where they are is in `user-dirs.dirs` in the
//! user's configuration, written in the user's language by the desktop; a folder the user removed
//! is listed as the home folder itself, which says it is turned off.

use std::path::{Path, PathBuf};

/// One of the user's folders.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UserDir {
    /// The desktop.
    Desktop,
    /// Downloads.
    Download,
    /// Documents.
    Documents,
    /// Pictures.
    Pictures,
    /// Music.
    Music,
    /// Videos.
    Videos,
    /// Documents the New menu can copy.
    Templates,
}

impl UserDir {
    /// The variable `user-dirs.dirs` names it by (`XDG_DESKTOP_DIR`).
    const fn variable(self) -> &'static str {
        match self {
            Self::Desktop => "XDG_DESKTOP_DIR",
            Self::Download => "XDG_DOWNLOAD_DIR",
            Self::Documents => "XDG_DOCUMENTS_DIR",
            Self::Pictures => "XDG_PICTURES_DIR",
            Self::Music => "XDG_MUSIC_DIR",
            Self::Videos => "XDG_VIDEOS_DIR",
            Self::Templates => "XDG_TEMPLATES_DIR",
        }
    }

    /// Its folder under the home folder where the desktop left everything in English.
    const fn default_name(self) -> &'static str {
        match self {
            Self::Desktop => "Desktop",
            Self::Download => "Downloads",
            Self::Documents => "Documents",
            Self::Pictures => "Pictures",
            Self::Music => "Music",
            Self::Videos => "Videos",
            Self::Templates => "Templates",
        }
    }

    /// Where it is: as `dirs` (the text of `user-dirs.dirs`) says for the user whose home folder
    /// is `home`, else under `home` by its English name, but only where that folder exists. A
    /// folder turned off (listed as the home folder) is `None`.
    pub fn path(self, dirs: &str, home: &Path) -> Option<PathBuf> {
        if let Some(path) = entry(dirs, self.variable()) {
            let path = expand(path, home)?;
            // The user removed the folder: it is the home folder now.
            return (path != home).then_some(path);
        }
        let path = home.join(self.default_name());
        path.is_dir().then_some(path)
    }
}

/// The value of `variable` in `dirs`: `XDG_DOWNLOAD_DIR="$HOME/Downloads"`.
fn entry<'a>(dirs: &'a str, variable: &str) -> Option<&'a str> {
    dirs.lines().find_map(|line| {
        let (name, value) = line.split_once('=')?;
        (name.trim() == variable).then(|| value.trim())
    })
}

/// A value of `user-dirs.dirs`: in double quotes, with `$HOME` (or `${HOME}`) for the home
/// folder, and a path relative to it written without one.
fn expand(value: &str, home: &Path) -> Option<PathBuf> {
    let value = value.trim().strip_prefix('"')?.strip_suffix('"')?;
    let rest = value
        .strip_prefix("${HOME}")
        .or_else(|| value.strip_prefix("$HOME"));
    Some(match rest {
        Some(rest) => home.join(rest.strip_prefix('/').unwrap_or(rest)),
        // Relative to the home folder, as the specification allows.
        None if std::path::Path::new(value).is_absolute() => PathBuf::from(value),
        None => home.join(value),
    })
}

/// [`UserDir::path`] for the user's own file, `$XDG_CONFIG_HOME/user-dirs.dirs` (`~/.config`).
pub fn user_dir(dir: UserDir) -> Option<PathBuf> {
    let home = std::env::var_os("HOME").map(PathBuf::from)?;
    let config = match std::env::var_os("XDG_CONFIG_HOME").filter(|value| !value.is_empty()) {
        Some(config) => PathBuf::from(config),
        None => home.join(".config"),
    };
    let dirs = std::fs::read_to_string(config.join("user-dirs.dirs")).unwrap_or_default();
    dir.path(&dirs, &home)
}

#[cfg(test)]
mod tests {
    use super::*;

    const DIRS: &str = "
# This file is written by xdg-user-dirs-update
XDG_DESKTOP_DIR=\"$HOME/桌面\"
XDG_DOWNLOAD_DIR=\"${HOME}/Downloads\"
XDG_TEMPLATES_DIR=\"$HOME/Templates\"
XDG_PUBLICSHARE_DIR=\"$HOME\"
XDG_DOCUMENTS_DIR=\"Documents\"
XDG_MUSIC_DIR=\"$HOME/Music\"
XDG_PICTURES_DIR=\"$HOME/Pictures\"
XDG_VIDEOS_DIR=\"$HOME/Videos\"
";

    #[test]
    fn the_folders_are_read_from_the_desktops_file() {
        let home = Path::new("/home/me");
        let dir = |dir: UserDir| dir.path(DIRS, home);
        assert_eq!(dir(UserDir::Desktop), Some(PathBuf::from("/home/me/桌面")));
        assert_eq!(
            dir(UserDir::Download),
            Some(PathBuf::from("/home/me/Downloads"))
        );
        assert_eq!(
            dir(UserDir::Documents),
            Some(PathBuf::from("/home/me/Documents"))
        );
        assert_eq!(
            dir(UserDir::Pictures),
            Some(PathBuf::from("/home/me/Pictures"))
        );
        assert_eq!(dir(UserDir::Music), Some(PathBuf::from("/home/me/Music")));
        assert_eq!(dir(UserDir::Videos), Some(PathBuf::from("/home/me/Videos")));
        assert_eq!(
            dir(UserDir::Templates),
            Some(PathBuf::from("/home/me/Templates"))
        );
    }

    #[test]
    fn a_folder_turned_off_is_none() {
        let home = Path::new("/home/me");
        assert_eq!(
            UserDir::Desktop.path("XDG_DESKTOP_DIR=\"$HOME\"\n", home),
            None
        );
        assert_eq!(
            UserDir::Templates.path("XDG_TEMPLATES_DIR=\"$HOME/\"\n", home),
            None
        );
        assert_eq!(
            UserDir::Music.path(DIRS, Path::new("/someone/else")),
            Some(PathBuf::from("/someone/else/Music"))
        );
        assert_eq!(expand("\"$HOME\"", home), Some(PathBuf::from("/home/me")));
        assert_eq!(
            expand("\"${HOME}/\"", home),
            Some(PathBuf::from("/home/me"))
        );
        assert_eq!(expand("no quotes", home), None);
        assert_eq!(entry(DIRS, "XDG_NO_DIR"), None);
    }

    /// Without the desktop's file, a folder is had only where it is (this test's own).
    #[test]
    fn without_a_file_only_a_folder_that_is_there_is_named() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path();
        assert_eq!(UserDir::Desktop.path("", home), None);
        std::fs::create_dir(home.join("Desktop")).unwrap();
        assert_eq!(UserDir::Desktop.path("", home), Some(home.join("Desktop")));
        assert_eq!(UserDir::Download.path("# nothing", home), None);
    }
}
