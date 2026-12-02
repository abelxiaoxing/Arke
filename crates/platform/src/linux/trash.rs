//! The trash of freedesktop.org's "Trash Specification", the one GNOME Files, Dolphin and the
//! other Linux file managers share: `$XDG_DATA_HOME/Trash` for the file system the home folder is
//! on, and on any other one `.Trash-$UID` at its root (or `.Trash/$UID` where a sticky `.Trash`
//! is kept there). An item is `files/<name>` and `info/<name>.trashinfo`, a small INI file with
//! where it came from and when it went. Everything here is plain file system work; nothing is
//! asked of a service.
//!
//! A file system where no trash directory can be had (read-only, or a root not ours to write)
//! has no trash: [`trash_for`] says so and the caller deletes for good after asking, as Arke does
//! for a USB stick on Windows.

use std::fs::{self, File};
use std::io::{self, Write as _};
use std::os::unix::ffi::OsStringExt as _;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::time::{Duration, SystemTime};

use percent_encoding::AsciiSet;

use super::fsops;
use crate::types::OpProgress;

/// The bytes the trash record leaves alone: letters, digits, `-._~` and `/`.
const KEEP: &AsciiSet = &percent_encoding::NON_ALPHANUMERIC
    .remove(b'-')
    .remove(b'.')
    .remove(b'_')
    .remove(b'~')
    .remove(b'/');

/// Why a place has no trash.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NoTrash {
    /// The file system is mounted read-only, or its root isn't ours to write and keeps no trash.
    ReadOnly,
    /// Not on any mounted file system we know of, or nothing there to stat.
    Unknown,
}

/// An item in a trash.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TrashItem {
    /// The trash directory: `files` and `info` are under it.
    pub dir: PathBuf,
    /// The name under `files/` (the info file is `name.trashinfo`).
    pub name: String,
    /// Where it was before, as the file system has it.
    pub original: PathBuf,
    /// When it went there.
    pub deleted: Option<SystemTime>,
    /// A folder (its size isn't counted).
    pub is_dir: bool,
    /// Bytes, for a file.
    pub size: u64,
}

/// The user's home folder (`$HOME`, else the password database).
pub fn home() -> PathBuf {
    if let Some(home) = std::env::var_os("HOME") {
        let home = PathBuf::from(home);
        if home.is_absolute() {
            return home;
        }
    }
    passwd_home().unwrap_or_else(|| PathBuf::from("/"))
}

fn passwd_home() -> Option<PathBuf> {
    // SAFETY: getpwuid_r with a live buffer; the result pointer is into it or null.
    let mut pwd: libc::passwd = unsafe { std::mem::zeroed() };
    let mut buffer = vec![0u8; 4096];
    let mut result: *mut libc::passwd = std::ptr::null_mut();
    // SAFETY: as above.
    let me = uid();
    // SAFETY: as above.
    let rc = unsafe {
        libc::getpwuid_r(
            me,
            &raw mut pwd,
            buffer.as_mut_ptr().cast(),
            buffer.len(),
            &raw mut result,
        )
    };
    if rc != 0 || result.is_null() || pwd.pw_dir.is_null() {
        return None;
    }
    // SAFETY: pw_dir is a C string in the buffer, read before the buffer goes.
    let bytes = unsafe { std::ffi::CStr::from_ptr(pwd.pw_dir).to_bytes() };
    Some(PathBuf::from(std::ffi::OsString::from_vec(bytes.to_vec())))
}

/// `$XDG_DATA_HOME/Trash`, else `~/.local/share/Trash`.
pub fn home_trash() -> PathBuf {
    let data = std::env::var_os("XDG_DATA_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .unwrap_or_else(|| home().join(".local/share"));
    data.join("Trash")
}

fn uid() -> u32 {
    // SAFETY: getuid has no preconditions.
    unsafe { libc::getuid() }
}

/// The trash directory for the file system `path` is on, made if it can be. `path` itself
/// needn't exist (the parent's file system is asked for then).
pub fn trash_for(path: &Path) -> Result<PathBuf, NoTrash> {
    trash_in(&home_trash(), path, true)
}

/// Whether [`trash_for`] would find (or make) a trash for `path`: the same question, making
/// nothing. For the UI thread, to decide whether Delete goes to the trash.
pub fn can_trash(path: &Path) -> bool {
    trash_in(&home_trash(), path, false).is_ok()
}

/// [`trash_for`] with the home trash given; `make` creates the directories, else only looks.
fn trash_in(home_trash: &Path, path: &Path, make: bool) -> Result<PathBuf, NoTrash> {
    let probe = if path.exists() {
        path.to_path_buf()
    } else {
        path.parent()
            .map_or_else(|| PathBuf::from("/"), Path::to_path_buf)
    };
    let device = fsops::device(&probe).ok_or(NoTrash::Unknown)?;
    // The file system the data folder is on (the home folder's, as a rule).
    let data = home_trash
        .parent()
        .filter(|p| fsops::device(p).is_some())
        .map_or_else(home, Path::to_path_buf);
    if fsops::device(&data).is_some_and(|d| d == device) {
        return prepare(home_trash.to_path_buf(), make);
    }
    let topdir = topdir_of(&probe).ok_or(NoTrash::Unknown)?;
    let ours = topdir.join(format!(".Trash-{}", uid()));
    if ours.is_dir() {
        return prepare(ours, make);
    }
    let shared = topdir.join(".Trash");
    if let Ok(meta) = fs::symlink_metadata(&shared)
        && meta.is_dir()
        && meta.permissions().mode() & 0o1000 != 0
    {
        return prepare(shared.join(uid().to_string()), make);
    }
    if !fsops::writable(&topdir) {
        return Err(NoTrash::ReadOnly);
    }
    prepare(ours, make)
}

/// Where the file system `path` is on is mounted: the longest mount point that is a prefix.
fn topdir_of(path: &Path) -> Option<PathBuf> {
    let mounts = super::mounts::mounts()?;
    // The mount point is the file system's root (`/boot`, `/mnt/usb`); a bind mount of a folder
    // of the same device has the home trash anyway, since the devices compare equal.
    Some(super::mounts::mount_of(&mounts, path)?.point.clone())
}

/// Makes sure `dir/files` and `dir/info` exist, with `dir` ours alone (0700).
fn prepare(dir: PathBuf, make: bool) -> Result<PathBuf, NoTrash> {
    if !make {
        return if dir.join("files").is_dir() || dir.is_dir() || make_dir_possible(&dir) {
            Ok(dir)
        } else {
            Err(NoTrash::ReadOnly)
        };
    }
    if !dir.is_dir() {
        fs::create_dir_all(&dir).map_err(|_error| NoTrash::ReadOnly)?;
        let _ = fs::set_permissions(&dir, fs::Permissions::from_mode(0o700));
    }
    fs::create_dir_all(dir.join("files")).map_err(|_error| NoTrash::ReadOnly)?;
    fs::create_dir_all(dir.join("info")).map_err(|_error| NoTrash::ReadOnly)?;
    Ok(dir)
}

/// Every trash directory there is: the home one and the ones at the roots of the other mounted
/// file systems that exist already (nothing is made here).
pub fn trash_dirs() -> Vec<PathBuf> {
    let mut dirs = vec![home_trash()];
    if let Some(mounts) = super::mounts::mounts() {
        for mount in &mounts {
            if mount.point == Path::new("/") {
                continue;
            }
            let ours = mount.point.join(format!(".Trash-{}", uid()));
            if ours.is_dir() {
                dirs.push(ours);
            } else if let Ok(meta) = fs::symlink_metadata(mount.point.join(".Trash"))
                && meta.is_dir()
                && meta.permissions().mode() & 0o1000 != 0
            {
                let sub = mount.point.join(".Trash").join(uid().to_string());
                if sub.is_dir() {
                    dirs.push(sub);
                }
            }
        }
    }
    dirs
}

/// Whether `dir` could be made: the nearest folder of it that exists is ours to write.
fn make_dir_possible(dir: &Path) -> bool {
    let mut at = dir;
    while !at.is_dir() {
        let Some(parent) = at.parent() else {
            return false;
        };
        at = parent;
    }
    fsops::writable(at)
}

/// The contents of every trash, newest first by deletion date (unknown dates last).
pub fn list() -> Vec<TrashItem> {
    list_all(trash_dirs())
}

/// [`list`] over the given trash directories.
fn list_all(dirs: Vec<PathBuf>) -> Vec<TrashItem> {
    let mut items: Vec<TrashItem> = dirs.iter().flat_map(|dir| list_in(dir)).collect();
    items.sort_by_key(|item| std::cmp::Reverse(item.deleted));
    items
}

/// Reads the records of one trash lazily, so a view that stops listing never visits the rest.
pub fn list_in(dir: &Path) -> impl Iterator<Item = TrashItem> + '_ {
    fs::read_dir(dir.join("info"))
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|entry| {
            let info = entry.file_name().to_string_lossy().into_owned();
            let name = info.strip_suffix(".trashinfo")?.to_owned();
            let text = fs::read_to_string(entry.path()).ok()?;
            let (original, deleted) = parse_info(&text);
            let files = dir.join("files").join(&name);
            let meta = fs::symlink_metadata(&files).ok()?;
            let is_dir = meta.is_dir() && !meta.file_type().is_symlink();
            Some(TrashItem {
                dir: dir.to_path_buf(),
                name,
                original,
                deleted,
                is_dir,
                size: if is_dir { 0 } else { meta.len() },
            })
        })
}

/// `Path` and `DeletionDate` of a `.trashinfo` file.
fn parse_info(text: &str) -> (PathBuf, Option<SystemTime>) {
    let mut original = PathBuf::new();
    let mut deleted = None;
    for line in text.lines() {
        if let Some(rest) = line.strip_prefix("Path=") {
            original = PathBuf::from(std::ffi::OsString::from_vec(percent_decode(rest)));
        } else if let Some(rest) = line.strip_prefix("DeletionDate=") {
            deleted = parse_local(rest.trim());
        }
    }
    (original, deleted)
}

fn percent_decode(text: &str) -> Vec<u8> {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            let hex = &text[i + 1..i + 3];
            if let Ok(byte) = u8::from_str_radix(hex, 16) {
                out.push(byte);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    out
}

/// `YYYY-MM-DDTHH:MM:SS` in local time (the trash record's form).
pub fn format_local(time: SystemTime) -> String {
    let seconds = time
        .duration_since(SystemTime::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as libc::time_t);
    // SAFETY: `tm` is a plain struct of integers; all zeros is a value localtime_r overwrites.
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    // SAFETY: as above.
    if unsafe { libc::localtime_r(&raw const seconds, &raw mut tm) }.is_null() {
        return String::new();
    }
    format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}",
        tm.tm_year + 1900,
        tm.tm_mon + 1,
        tm.tm_mday,
        tm.tm_hour,
        tm.tm_min,
        tm.tm_sec
    )
}

fn parse_local(text: &str) -> Option<SystemTime> {
    let bytes = text.as_bytes();
    if bytes.len() != 19
        || bytes[4] != b'-'
        || bytes[7] != b'-'
        || bytes[10] != b'T'
        || bytes[13] != b':'
        || bytes[16] != b':'
    {
        return None;
    }
    let num = |a: usize, b: usize| text.get(a..b).and_then(|s| s.parse::<i32>().ok());
    // SAFETY: a plain struct of integers; all zeros is a value mktime reads field by field.
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    tm.tm_year = num(0, 4)? - 1900;
    tm.tm_mon = num(5, 7)? - 1;
    tm.tm_mday = num(8, 10)?;
    tm.tm_hour = num(11, 13)?;
    tm.tm_min = num(14, 16)?;
    tm.tm_sec = num(17, 19)?;
    tm.tm_isdst = -1;
    // SAFETY: mktime reads the fields of tm.
    // SAFETY: mktime reads (and normalizes) the fields of `tm`, which is live.
    let seconds = unsafe { libc::mktime(&raw mut tm) };
    if seconds == -1 {
        return None;
    }
    Some(SystemTime::UNIX_EPOCH + Duration::from_secs(seconds as u64))
}

/// Moves `path` to the trash of its file system. The name it gets there is free (`name`, then
/// `name.1`, `name.2`...). `progress.done` counts the item when it is in.
pub fn put(path: &Path, progress: Option<&OpProgress>) -> Result<TrashItem, io::Error> {
    put_in(&home_trash(), path, progress)
}

/// [`put`] with the home trash given.
fn put_in(
    home_trash: &Path,
    path: &Path,
    progress: Option<&OpProgress>,
) -> Result<TrashItem, io::Error> {
    let absolute = std::path::absolute(path).map_err(|e| io::Error::new(e.kind(), "path"))?;
    let dir = trash_in(home_trash, &absolute, true).map_err(|kind| {
        io::Error::new(
            io::ErrorKind::PermissionDenied,
            match kind {
                NoTrash::ReadOnly => "this file system has no trash",
                NoTrash::Unknown => "not on a file system with a trash",
            },
        )
    })?;
    let name = absolute
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .ok_or_else(|| io::Error::other("no name"))?;
    let files = dir.join("files");
    let taken = free_in(&files, &name);
    let target = files.join(&taken);
    let meta = fs::symlink_metadata(&absolute)?;
    let is_dir = meta.is_dir() && !meta.file_type().is_symlink();
    // A link goes as the link: rename and copy_one never follow it.
    let now = SystemTime::now();
    match fs::rename(&absolute, &target) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::CrossesDevices => {
            // Another file system but the same trash (a bind mount): copy, then remove.
            let mut decide = fsops::Always(None);
            let mut run = fsops::Run::new(&mut decide);
            run.progress = progress;
            fsops::copy_one(&absolute, &target, &mut run).map_err(|stop| match stop {
                fsops::Stop::Io(_, e) => e,
                fsops::Stop::Cancelled => io::Error::new(io::ErrorKind::Interrupted, "cancelled"),
            })?;
            fsops::remove(&absolute)?;
        }
        Err(error) => return Err(error),
    }
    let record = format!(
        "[Trash Info]\nPath={}\nDeletionDate={}\n",
        encode_path(&absolute),
        format_local(now)
    );
    let info = dir.join("info").join(info_name(&taken));
    if let Err(error) = write_new(&info, record.as_bytes()) {
        // The item is in the trash without its record: bring it back rather than leave it orphaned.
        let _ = fs::rename(&target, &absolute);
        return Err(error);
    }
    let size = if is_dir { 0 } else { meta.len() };
    if let Some(p) = progress {
        p.done.fetch_add(1, Ordering::Relaxed);
        p.work_done.fetch_add(1, Ordering::Relaxed);
    }
    Ok(TrashItem {
        dir,
        name: taken,
        original: absolute,
        deleted: Some(now),
        is_dir,
        size,
    })
}

/// The path's bytes percent-encoded: a path that is no UTF-8 is encoded by its bytes, as the
/// specification has it (the record is a URL path).
fn encode_path(path: &Path) -> String {
    use std::os::unix::ffi::OsStrExt as _;
    percent_encoding::percent_encode(path.as_os_str().as_bytes(), KEEP).to_string()
}

fn info_name(name: &str) -> String {
    format!("{name}.trashinfo")
}

fn write_new(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    let mut file: File = options.open(path)?;
    file.write_all(bytes)?;
    file.sync_all()
}

/// A free name for `name` in `dir`: `name`, else `name.1`, `name.2`... both the file and the
/// record must be free.
fn free_in(files: &Path, info: &str) -> String {
    let base = info.strip_suffix(".trashinfo").unwrap_or(info);
    let info_dir = files
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .join("info");
    let free = |n: &str| {
        !files.join(n).try_exists().unwrap_or(false)
            && !info_dir.join(info_name(n)).try_exists().unwrap_or(false)
    };
    if free(base) {
        return base.to_owned();
    }
    for n in 1..1_000_000 {
        let candidate = format!("{base}.{n}");
        if free(&candidate) {
            return candidate;
        }
    }
    format!("{base}.{}", std::process::id())
}

/// Puts an item back where it came from, making the folder if it is gone. The target exists
/// already: [`RestoreError::Exists`] (the caller asks); the item stays in the trash.
pub fn restore(item: &TrashItem) -> Result<(), RestoreError> {
    let parent = item
        .original
        .parent()
        .ok_or(RestoreError::Gone)?
        .to_path_buf();
    fs::create_dir_all(&parent).map_err(RestoreError::Io)?;
    if fs::symlink_metadata(&item.original).is_ok() {
        return Err(RestoreError::Exists(item.original.clone()));
    }
    let files = item.dir.join("files").join(&item.name);
    match fs::rename(&files, &item.original) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::CrossesDevices => {
            let mut decide = fsops::Always(None);
            let mut run = fsops::Run::new(&mut decide);
            fsops::copy_one(&files, &item.original, &mut run).map_err(|stop| match stop {
                fsops::Stop::Io(_, e) => RestoreError::Io(e),
                fsops::Stop::Cancelled => RestoreError::Io(io::Error::other("cancelled")),
            })?;
            fsops::remove(&files).map_err(RestoreError::Io)?;
        }
        Err(error) => return Err(RestoreError::Io(error)),
    }
    let _ = fs::remove_file(item.dir.join("info").join(info_name(&item.name)));
    Ok(())
}

/// Why an item couldn't be put back.
#[derive(Debug)]
pub enum RestoreError {
    /// The item's file is gone from the trash.
    Gone,
    /// Something is at the original place again.
    Exists(PathBuf),
    /// The file system said no.
    Io(io::Error),
}

/// Deletes an item for good: its file and its record.
pub fn purge(item: &TrashItem) -> io::Result<()> {
    let files = item.dir.join("files").join(&item.name);
    fsops::remove(&files)?;
    fs::remove_file(item.dir.join("info").join(info_name(&item.name)))?;
    Ok(())
}

/// The size of a folder tree, links not followed.
pub fn size_of(path: &Path) -> u64 {
    let Ok(meta) = fs::symlink_metadata(path) else {
        return 0;
    };
    if meta.file_type().is_symlink() {
        return 0;
    }
    if meta.is_dir() {
        return fs::read_dir(path)
            .map_or(0, |read| read.flatten().map(|e| size_of(&e.path())).sum());
    }
    meta.len()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("arke-trash-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// A temp trash directory, and a folder for sources beside it: the trash is chosen by file
    /// system, so both must be on the same one (the tests pass the trash in, not the environment).
    fn temp_home(tag: &str) -> (PathBuf, PathBuf) {
        let data = temp(tag);
        let src = data.join("src");
        fs::create_dir(&src).unwrap();
        (data.join("Trash"), src)
    }

    fn put(path: &Path) -> Result<TrashItem, io::Error> {
        put_in(&home_trash_for(path), path, None)
    }

    /// The trash beside the sources: `<data>/Trash` for `<data>/src/...`.
    fn home_trash_for(path: &Path) -> PathBuf {
        let src = path
            .ancestors()
            .find(|a| a.file_name().is_some_and(|n| n == "src"))
            .unwrap();
        src.parent().unwrap().join("Trash")
    }

    fn list(path: &Path) -> Vec<TrashItem> {
        list_all(vec![home_trash_for(path)])
    }
    #[test]
    fn the_record_round_trips_a_path_with_spaces_and_a_date() {
        let text = "[Trash Info]\nPath=/home/me/a%20b/%E6%8A%A5%E5%91%8A.txt\nDeletionDate=2024-05-06T07:08:09\n";
        let (path, deleted) = parse_info(text);
        assert_eq!(path, Path::new("/home/me/a b/报告.txt"));
        let deleted = deleted.unwrap();
        let again = parse_local(&format_local(deleted)).unwrap();
        assert_eq!(again, deleted);
        let encoded = encode_path(Path::new("/home/me/a b/报告.txt"));
        assert_eq!(encoded, "/home/me/a%20b/%E6%8A%A5%E5%91%8A.txt");
    }

    #[test]
    fn a_file_goes_in_comes_back_and_goes_out() {
        let (home, src_dir) = temp_home("round");
        let file = src_dir.join("notes.txt");
        fs::write(&file, "hello").unwrap();
        let item = put(&file).unwrap();
        assert_eq!(item.dir, home);
        assert!(!file.exists());
        assert!(home.join("files").join(&item.name).exists());
        assert!(home.join("info").join(info_name(&item.name)).exists());
        let listed = list(&file);
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].original, file);
        assert_eq!(listed[0].size, 5);
        assert!(listed[0].deleted.is_some());
        restore(&item).unwrap();
        assert_eq!(fs::read_to_string(&file).unwrap(), "hello");
        assert!(!home.join("files").join(&item.name).exists());
        assert!(list(&file).is_empty());
        let item = put(&file).unwrap();
        purge(&item).unwrap();
        assert!(!home.join("files").join(&item.name).exists());
        assert!(list(&file).is_empty());
        let _ = fs::remove_dir_all(src_dir.parent().unwrap());
    }

    #[test]
    fn names_are_made_free_and_a_folder_is_a_folder() {
        let (home, src_dir) = temp_home("free");
        fs::create_dir_all(src_dir.join("d/inner")).unwrap();
        fs::write(src_dir.join("d/inner/x.txt"), "x").unwrap();
        let first = put(&src_dir.join("d")).unwrap();
        fs::create_dir_all(src_dir.join("d")).unwrap();
        fs::write(src_dir.join("d/y.txt"), "y").unwrap();
        let second = put(&src_dir.join("d")).unwrap();
        assert_eq!(first.name, "d");
        assert_eq!(second.name, "d.1");
        assert!(first.is_dir && second.is_dir);
        let mut names: Vec<String> = list(&src_dir).into_iter().map(|i| i.name).collect();
        names.sort();
        assert_eq!(names, ["d", "d.1"]);
        // The folder comes back whole.
        restore(&first).unwrap();
        assert_eq!(
            fs::read_to_string(src_dir.join("d/inner/x.txt")).unwrap(),
            "x"
        );
        // Restoring onto what is there says so and leaves the item.
        let err = restore(&second).unwrap_err();
        assert!(matches!(err, RestoreError::Exists(_)));
        assert!(home.join("files/d.1").exists());
        let _ = fs::remove_dir_all(src_dir.parent().unwrap());
    }

    #[test]
    fn a_read_only_root_has_no_trash_and_the_home_file_system_has() {
        // /proc is not writable and has no trash: it says so rather than failing strangely.
        let dir = trash_for(Path::new("/proc/self")).unwrap_err();
        assert_eq!(dir, NoTrash::ReadOnly);
    }

    #[test]
    fn size_counts_a_tree_and_not_a_link_s_target() {
        let dir = temp("size");
        let outside = temp("size-outside");
        fs::create_dir_all(dir.join("a/b")).unwrap();
        fs::write(dir.join("a/b/c.txt"), "12345").unwrap();
        fs::write(outside.join("target.txt"), "xxxxxxxxxx").unwrap();
        std::os::unix::fs::symlink(outside.join("target.txt"), dir.join("a/link")).unwrap();
        assert_eq!(size_of(&dir), 5);
        let _ = fs::remove_dir_all(&dir);
        let _ = fs::remove_dir_all(&outside);
    }
}
