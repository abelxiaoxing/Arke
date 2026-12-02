//! The XDG autostart entry is separate from the file manager's application entry.
//! Only an entry written by Arke is ever replaced or removed.

use std::fs;
use std::io::{self, Write as _};
use std::path::Path;

const FILE: &str = "arke.desktop";
const HEADER: &str = "[Desktop Entry]\nX-Arke-Managed-Autostart=true\n";

pub(super) fn set(on: bool) -> io::Result<()> {
    let root = crate::paths::roaming_root()
        .filter(|root| root.is_absolute())
        .or_else(|| {
            std::env::var_os("HOME")
                .map(std::path::PathBuf::from)
                .filter(|home| home.is_absolute())
                .map(|home| home.join(".config"))
        })
        .ok_or_else(|| io::Error::other("no absolute XDG configuration directory"))?;
    let exe = on.then(launcher).transpose()?;
    write_entry(&root.join("autostart"), exe.as_deref())
}

/// The executable to persist in a desktop entry. An AppImage mount disappears at exit.
pub(super) fn launcher() -> io::Result<std::path::PathBuf> {
    let exe = std::env::current_exe()?;
    if let (Some(dir), Some(image)) = (std::env::var_os("APPDIR"), std::env::var_os("APPIMAGE"))
        && exe == Path::new(&dir).join("bin/arke")
        && Path::new(&image).is_absolute()
    {
        return Ok(image.into());
    }
    Ok(exe)
}

fn write_entry(dir: &Path, exe: Option<&Path>) -> io::Result<()> {
    let path = dir.join(FILE);
    let existing = match fs::symlink_metadata(&path) {
        Ok(meta) if meta.is_file() => Some(fs::read(&path)?),
        Ok(_) => return collision(&path, exe.is_some()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => None,
        Err(error) => return Err(error),
    };
    if existing
        .as_ref()
        .is_some_and(|b| !b.starts_with(HEADER.as_bytes()))
    {
        return collision(&path, exe.is_some());
    }
    let Some(exe) = exe else {
        return if existing.is_some() {
            fs::remove_file(path)
        } else {
            Ok(())
        };
    };
    let exec = quote_executable(exe)?;
    let entry = format!(
        "{HEADER}Type=Application\nName=Arke\nExec={exec} --background\nIcon=arke\nTerminal=false\n"
    );
    if existing.as_deref() == Some(entry.as_bytes()) {
        return Ok(());
    }
    fs::create_dir_all(dir)?;
    let mut temp = tempfile::NamedTempFile::new_in(dir)?;
    temp.write_all(entry.as_bytes())?;
    if existing.is_some() {
        temp.persist(path)?;
    } else {
        temp.persist_noclobber(path)?;
    }
    Ok(())
}

fn collision(path: &Path, enabling: bool) -> io::Result<()> {
    if enabling {
        Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            format!("not overwriting {}", path.display()),
        ))
    } else {
        Ok(())
    }
}

/// The desktop entry string escapes are decoded *before* Exec's quoting and field codes.
/// Unlike a shell command, a literal dollar therefore needs two backslashes and a backslash four.
pub(super) fn quote_executable(exe: &Path) -> io::Result<String> {
    let name = exe.to_str().filter(|s| !s.contains('=')).ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "executable path cannot be represented in a desktop entry",
        )
    })?;
    let mut quoted = String::from("\"");
    for ch in name.chars() {
        match ch {
            '\\' => quoted.push_str(r"\\\\"),
            '"' | '`' | '$' => {
                quoted.push_str(r"\\");
                quoted.push(ch);
            }
            '%' => quoted.push_str("%%"),
            '\n' => quoted.push_str(r"\n"),
            '\t' => quoted.push_str(r"\t"),
            '\r' => quoted.push_str(r"\r"),
            c => quoted.push(c),
        }
    }
    quoted.push('"');
    Ok(quoted)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn entry_follows_a_moved_executable_and_is_removed_on_disable() {
        let profile = tempfile::tempdir().unwrap();
        let dir = profile.path().join("autostart");
        write_entry(&dir, Some(Path::new("/opt/arke-old"))).unwrap();
        write_entry(&dir, Some(Path::new("/my app/\"$`\\50%/arke"))).unwrap();
        let text = fs::read_to_string(dir.join(FILE)).unwrap();
        assert!(
            text.lines()
                .any(|line| line == r#"Exec="/my app/\\"\\$\\`\\\\50%%/arke" --background"#)
        );
        write_entry(&dir, None).unwrap();
        assert!(!dir.join(FILE).exists());
    }

    #[test]
    fn unrelated_file_and_symlink_are_left_alone() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("elsewhere.desktop");
        fs::write(&target, HEADER).unwrap();
        let entry = dir.path().join(FILE);
        std::os::unix::fs::symlink(&target, &entry).unwrap();
        assert!(write_entry(dir.path(), Some(Path::new("/bin/arke"))).is_err());
        write_entry(dir.path(), None).unwrap();
        assert!(entry.is_symlink());
        assert_eq!(fs::read_to_string(&target).unwrap(), HEADER);
        fs::remove_file(&entry).unwrap();
        fs::write(&entry, "[Desktop Entry]\nExec=some-other-app").unwrap();
        assert!(write_entry(dir.path(), Some(Path::new("/bin/arke"))).is_err());
        write_entry(dir.path(), None).unwrap();
        assert_eq!(
            fs::read_to_string(entry).unwrap(),
            "[Desktop Entry]\nExec=some-other-app"
        );
    }
}
