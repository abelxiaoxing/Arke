//! The desktop's recent files as Home's neutral entries, and recording successful opens.
//!
//! Both entry points run on the shell's background threads. Recording is best-effort: a read-only
//! home folder or an absent XDG data directory must not undo an otherwise successful open.

use std::path::Path;

use arke_platform::linux::{desktop, recent};

/// Whether the desktop allows recent-file history to be kept and shown.
pub(crate) fn enabled() -> bool {
    recent::enabled()
}

/// Up to `limit` local recent files, newest first and without duplicate paths.
pub(crate) fn recent_files(limit: usize) -> Vec<crate::home::RecentFile> {
    into_home(recent::read(limit))
}

fn into_home(files: Vec<recent::Recent>) -> Vec<crate::home::RecentFile> {
    files
        .into_iter()
        .map(|file| crate::home::RecentFile {
            path: file.path,
            used: file.used,
        })
        .collect()
}

#[cfg(test)]
fn recent_files_from(data_home: &Path, limit: usize) -> Vec<crate::home::RecentFile> {
    into_home(recent::read_from(data_home, limit))
}

/// Records a successfully opened local file. The caller has already distinguished files from
/// folders, so this does not stat `path`; the MIME database is read only to describe the bookmark.
pub(crate) fn record(path: &Path) {
    let dirs = desktop::Dirs::from_env();
    let mime = path.file_name().map_or_else(
        || desktop::OCTET_STREAM.to_owned(),
        |name| desktop::mime_type_of(&name.to_string_lossy(), &dirs.data),
    );
    if let Err(error) = recent::record(path, &mime) {
        log::debug!("could not record recent file {}: {error}", path.display());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn home_entries_come_from_an_injected_desktop_data_directory() {
        let data = tempfile::tempdir().unwrap();
        let path = data.path().join("not-opened-by-this-test.txt");
        std::fs::write(
            data.path().join("recently-used.xbel"),
            format!(
                "<xbel><bookmark href=\"file://{}\" added=\"2026-01-01T00:00:00Z\"/></xbel>",
                path.display()
            ),
        )
        .unwrap();
        let files = recent_files_from(data.path(), 1);
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].path, path);
    }
}
