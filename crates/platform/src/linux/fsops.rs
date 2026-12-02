//! Copying, moving and removing files on Linux in plain POSIX, in shapes that leave room for the
//! caller: to count the work for a progress bar, to stop between items, and to decide what
//! happens where the target already exists (replace, skip, keep both, or merge two folders).
//! Windows leaves all of that to `IFileOperation`; here Arke owns it.
//!
//! What is kept of a file: its permission bits and its times (ownership can't be kept by a user
//! that isn't the owner). A symbolic link is copied as the link, never followed. A move is a
//! `rename` where the file system allows it (one file system), else a copy and then the removal
//! of the source, which only starts once the copy is whole.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Write as _};
use std::os::unix::fs::MetadataExt as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;

use crate::types::OpProgress;

/// A target that exists already.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Conflict {
    /// What is copied or moved.
    pub source: PathBuf,
    /// Where it would go, and what is there: a file, a folder or a link.
    pub target: PathBuf,
    /// Whether what is there is a folder.
    pub target_is_dir: bool,
    /// Whether the source is a folder (two folders can merge).
    pub source_is_dir: bool,
}

/// What to do about a [`Conflict`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Decision {
    /// The target is removed first (a folder replaced by a file, a file by a folder, or one by one).
    Replace,
    /// The source is left where it is and the target as it was.
    Skip,
    /// The source goes next to the target under a name that is free (`report (2).txt`).
    KeepBoth,
    /// Two folders become one: the source's items go into the target.
    Merge,
    /// Nothing more happens; what is done so far stays done.
    Cancel,
}

/// An error from the engine: `io` for one item, `cancelled` once the stop was asked for.
#[derive(Debug)]
pub enum Stop {
    /// The item and what went wrong with it.
    Io(PathBuf, io::Error),
    /// The stop flag came up.
    Cancelled,
}

impl Stop {
    fn io(path: impl Into<PathBuf>, error: io::Error) -> Self {
        Self::Io(path.into(), error)
    }
}

/// An item that failed while the rest went on.
#[derive(Debug)]
pub struct Failure {
    /// The item.
    pub path: PathBuf,
    /// What went wrong.
    pub error: io::Error,
}

/// Asks about a conflict; a background thread shows Arke's dialog for it.
pub trait Decide {
    /// The decision; called with the conflicts in the order they come.
    fn decide(&mut self, conflict: &Conflict) -> Decision;
}

impl<F: FnMut(&Conflict) -> Decision> Decide for F {
    fn decide(&mut self, conflict: &Conflict) -> Decision {
        self(conflict)
    }
}

/// Replaces everything: the choice of a test or a "yes to all" caller.
#[derive(Clone, Copy, Debug, Default)]
pub struct Always(pub Option<Decision>);

impl Decide for Always {
    fn decide(&mut self, _conflict: &Conflict) -> Decision {
        self.0.unwrap_or(Decision::Replace)
    }
}

/// What the run is told: the decisions, the progress and the stop flag. `None` for the progress
/// runs everything to the end without counting.
pub struct Run<'a> {
    /// What to do where the target exists.
    pub decide: &'a mut dyn Decide,
    /// Counted as the work goes; its stop flag is watched. `None` to run to the end.
    pub progress: Option<&'a OpProgress>,
    /// Read the whole source once more after a copy and compare (`Settings::verify_copies`).
    pub verify: bool,
}

impl<'a> Run<'a> {
    /// A run without a progress bar and without verification.
    pub fn new(decide: &'a mut dyn Decide) -> Self {
        Self {
            decide,
            progress: None,
            verify: false,
        }
    }

    /// Whether the stop flag is up.
    pub fn stopped(&self) -> bool {
        self.progress
            .is_some_and(|p| p.cancel.load(Ordering::Relaxed))
    }

    fn item_done(&self) {
        if let Some(p) = self.progress {
            p.done.fetch_add(1, Ordering::Relaxed);
            p.work_done.fetch_add(1, Ordering::Relaxed);
        }
    }
}

/// Counts what a job will touch: items and bytes, for the progress bar. Symlinks and folders
/// count as items without bytes. What can't be read counts as one item (it fails later).
pub fn measure(paths: impl IntoIterator<Item = impl AsRef<Path>>, progress: &OpProgress) {
    let (mut items, mut bytes) = (0u64, 0u64);
    for path in paths {
        let path = path.as_ref();
        let Ok(meta) = fs::symlink_metadata(path) else {
            items += 1;
            continue;
        };
        count_tree(path, &meta, &mut items, &mut bytes);
    }
    progress.work_total.store(items, Ordering::Relaxed);
    progress.work_in_bytes.store(false, Ordering::Relaxed);
    progress.bytes_total.store(bytes, Ordering::Relaxed);
}

fn count_tree(path: &Path, meta: &fs::Metadata, items: &mut u64, bytes: &mut u64) {
    *items += 1;
    if meta.file_type().is_symlink() {
        return;
    }
    if meta.is_dir() {
        if let Ok(read) = fs::read_dir(path) {
            for entry in read.flatten() {
                match entry.metadata() {
                    Ok(m) => count_tree(&entry.path(), &m, items, bytes),
                    Err(_) => *items += 1,
                }
            }
        }
    } else {
        *bytes += meta.len();
    }
}

/// A free sibling, without interpreting the filename as text or following a dangling link.
fn free_target(path: &Path, directory: bool) -> io::Result<PathBuf> {
    let available = |p: &Path| match fs::symlink_metadata(p) {
        Ok(_) => Ok(false),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(true),
        Err(e) => Err(e),
    };
    if available(path)? {
        return Ok(path.to_owned());
    }
    let stem = if directory {
        path.file_name()
    } else {
        path.file_stem()
    }
    .ok_or_else(|| io::Error::other("no file name"))?;
    for n in 2..=u32::MAX {
        let mut name = stem.to_owned();
        name.push(format!(" ({n})"));
        if !directory && let Some(ext) = path.extension() {
            name.push(".");
            name.push(ext);
        }
        let candidate = path.with_file_name(name);
        if available(&candidate)? {
            return Ok(candidate);
        }
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        "no free file name",
    ))
}

/// The only resolution permitted at the exact destination of a settled transfer. Kept in the
/// elevation plan too, so a password does not authorize replacing a newly arrived file.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
pub enum Collision {
    /// Anything already at the target is a name conflict.
    Refuse,
    /// Choose a numbered sibling for a duplicate.
    Number,
    /// Only the regular file the user saw may be replaced.
    Replace {
        /// File size in the conflict dialog.
        size: u64,
        /// Last modification time in that same listing.
        modified: std::time::SystemTime,
    },
}

/// A move with the same exclusive-create guarantee as a copy's `create_new`, including when a
/// second process creates a file between our check and the rename.
pub fn rename_free(source: &Path, target: &Path) -> io::Result<()> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt as _;
    let from = CString::new(source.as_os_str().as_bytes())?;
    let to = CString::new(target.as_os_str().as_bytes())?;
    // SAFETY: both paths are NUL-terminated and valid for the duration of the syscall.
    let rc = unsafe {
        libc::renameat2(
            libc::AT_FDCWD,
            from.as_ptr(),
            libc::AT_FDCWD,
            to.as_ptr(),
            libc::RENAME_NOREPLACE,
        )
    };
    if rc == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

/// Installs `from` without replacing anything not approved by the user. If an approved target
/// exists, move it aside and check the file we actually obtained; a later arrival cannot be
/// overwritten. Restore the original on error; retain it in the backup if another writer won.
fn install(from: &Path, target: &Path, collision: Collision) -> io::Result<()> {
    let taken = match rename_free(from, target) {
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => e,
        result => return result,
    };
    let Collision::Replace { size, modified } = collision else {
        return Err(taken);
    };
    let chosen = |meta: &fs::Metadata| {
        crate::types::Seen::matches_file(
            size,
            Some(modified),
            &crate::types::Found {
                is_dir: !meta.is_file(),
                size: meta.len(),
                modified: meta.modified().ok(),
            },
        )
    };
    if !chosen(&fs::symlink_metadata(target)?) {
        return Err(taken);
    }
    let backup = tempfile::Builder::new()
        .prefix(".arke-replace-")
        .tempdir_in(
            target
                .parent()
                .ok_or_else(|| io::Error::other("no parent"))?,
        )?;
    let old = backup.path().join("original");
    match fs::rename(target, &old) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::NotFound => return rename_free(from, target),
        Err(e) => return Err(e),
    }
    let result = fs::symlink_metadata(&old).and_then(|meta| {
        if chosen(&meta) {
            rename_free(from, target)
        } else {
            Err(taken)
        }
    });
    if result.is_err()
        && let Err(e) = rename_free(&old, target)
    {
        let folder = backup.keep();
        return Err(io::Error::new(
            e.kind(),
            format!(
                "could not restore {}: {e}; original retained in {}",
                target.display(),
                folder.display()
            ),
        ));
    }
    result
}

/// One item and its settled name. Staging copies on the destination file system keeps partial
/// copies private, leaves the original on cancellation, and permits retrying just a denied item.
pub fn transfer_to(
    source: &Path,
    target: &Path,
    moving: bool,
    collision: Collision,
    run: &mut Run<'_>,
) -> Result<PathBuf, Stop> {
    if run.stopped() {
        return Err(Stop::Cancelled);
    }
    let meta = fs::symlink_metadata(source).map_err(|e| Stop::io(source, e))?;
    let parent = target
        .parent()
        .ok_or_else(|| Stop::io(target, io::Error::other("no parent")))?;
    if meta.is_dir()
        && parent
            .canonicalize()
            .map_err(|e| Stop::io(parent, e))?
            .starts_with(source.canonicalize().map_err(|e| Stop::io(source, e))?)
    {
        return Err(Stop::io(
            target,
            io::Error::new(
                io::ErrorKind::InvalidInput,
                "a folder cannot contain its own copy",
            ),
        ));
    }
    let target = match collision {
        Collision::Number => free_target(target, meta.is_dir()).map_err(|e| Stop::io(target, e))?,
        _ => target.to_path_buf(),
    };
    if moving {
        match install(source, &target, collision) {
            Ok(()) => {
                run.item_done();
                return Ok(target);
            }
            Err(e) if e.kind() == io::ErrorKind::CrossesDevices => {}
            Err(e) => return Err(Stop::io(&target, e)),
        }
    }
    if matches!(collision, Collision::Refuse) && fs::symlink_metadata(&target).is_ok() {
        return Err(Stop::io(&target, io::ErrorKind::AlreadyExists.into()));
    }
    let staging = tempfile::Builder::new()
        .prefix(".arke-copy-")
        .tempdir_in(parent)
        .map_err(|e| Stop::io(parent, e))?;
    let copy = staging.path().join("item");
    copy_one(source, &copy, run)?;
    if run.stopped() {
        return Err(Stop::Cancelled);
    }
    install(&copy, &target, collision).map_err(|e| Stop::io(&target, e))?;
    if moving {
        remove(source).map_err(|e| Stop::io(source, e))?;
    }
    Ok(target)
}

/// Removes a file, a link or a folder tree. A link goes as itself. Fails at the first item that
/// can't be removed, after removing what came before it.
pub fn remove(path: &Path) -> io::Result<()> {
    let meta = fs::symlink_metadata(path)?;
    if meta.file_type().is_symlink() || !meta.is_dir() {
        fs::remove_file(path)
    } else {
        remove_tree(path)
    }
}

fn remove_tree(dir: &Path) -> io::Result<()> {
    let mut failures = Vec::new();
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        if let Err(error) = remove(&path) {
            failures.push((path, error));
        }
    }
    if let Some((path, error)) = failures.pop() {
        // The rest is reported by the one that failed first: the caller names the folder.
        let _ = path;
        return Err(error);
    }
    fs::remove_dir(dir)
}

/// Copies each of `sources` into `dest` (a folder that exists). Items whose target exists follow
/// the decisions. Returns the copies made and the failures; `Stop::Cancelled` once stopped.
pub fn copy_into(
    sources: &[PathBuf],
    dest: &Path,
    run: &mut Run<'_>,
) -> (Vec<PathBuf>, Vec<Failure>) {
    let (mut made, mut failed) = (Vec::new(), Vec::new());
    for source in sources {
        if run.stopped() {
            break;
        }
        let Some(name) = source.file_name() else {
            failed.push(Failure {
                path: source.clone(),
                error: io::Error::other("no name"),
            });
            continue;
        };
        match place(source, &dest.join(name), run, false) {
            Ok(Placed::Done(path)) => made.push(path),
            Ok(Placed::Merged(children)) => made.extend(children),
            Ok(Placed::Skipped) => {}
            Err(Stop::Io(path, error)) => failed.push(Failure { path, error }),
            Err(Stop::Cancelled) => break,
        }
    }
    (made, failed)
}

/// Moves each of `sources` into `dest` (a folder that exists): a rename where possible, else a
/// copy and the removal of the source. Returns the moved paths and the failures.
pub fn move_into(
    sources: &[PathBuf],
    dest: &Path,
    run: &mut Run<'_>,
) -> (Vec<PathBuf>, Vec<Failure>) {
    let (mut moved, mut failed) = (Vec::new(), Vec::new());
    for source in sources {
        if run.stopped() {
            break;
        }
        let Some(name) = source.file_name() else {
            continue;
        };
        let target = dest.join(name);
        match place(source, &target, run, true) {
            Ok(Placed::Done(path)) => moved.push(path),
            Ok(Placed::Merged(children)) => moved.extend(children),
            Ok(Placed::Skipped) => {}
            Err(Stop::Io(path, error)) => failed.push(Failure { path, error }),
            Err(Stop::Cancelled) => break,
        }
    }
    (moved, failed)
}

enum Placed {
    Done(PathBuf),
    // Only the new items can be undone, never the entire existing destination directory.
    Merged(Vec<PathBuf>),
    Skipped,
}

/// Puts `source` at `target`: a copy, or (`moving`) a rename with the copy fallback.
fn place(source: &Path, target: &Path, run: &mut Run<'_>, moving: bool) -> Result<Placed, Stop> {
    let meta = fs::symlink_metadata(source).map_err(|e| Stop::io(source, e))?;
    let source_is_dir = meta.is_dir();
    if source_is_dir {
        let from = source.canonicalize().map_err(|e| Stop::io(source, e))?;
        let parent = target
            .parent()
            .ok_or_else(|| Stop::io(target, io::Error::other("no parent")))?;
        if parent
            .canonicalize()
            .map_err(|e| Stop::io(parent, e))?
            .starts_with(from)
        {
            return Err(Stop::io(
                target,
                io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "a folder cannot contain its own copy",
                ),
            ));
        }
    }
    let mut target = target.to_path_buf();
    let mut merged = false;
    if let Some(existing) = match fs::symlink_metadata(&target) {
        Ok(existing) => Some(existing),
        Err(e) if e.kind() == io::ErrorKind::NotFound => None,
        Err(e) => return Err(Stop::io(&target, e)),
    } {
        let conflict = Conflict {
            source: source.to_path_buf(),
            target: target.clone(),
            target_is_dir: existing.is_dir(),
            source_is_dir,
        };
        let both_dirs = source_is_dir && existing.is_dir();
        let decision = if (meta.dev(), meta.ino()) == (existing.dev(), existing.ino()) {
            if moving {
                Decision::Skip
            } else {
                Decision::KeepBoth
            }
        } else {
            run.decide.decide(&conflict)
        };
        match decision {
            Decision::Skip => {
                run.item_done();
                return Ok(Placed::Skipped);
            }
            Decision::Cancel => return Err(Stop::Cancelled),
            Decision::KeepBoth => {
                target = free_target(&target, source_is_dir).map_err(|e| Stop::io(&target, e))?;
            }
            // Two folders become one under either word; anything else can only be replaced.
            Decision::Merge | Decision::Replace if both_dirs => merged = true,
            Decision::Merge | Decision::Replace => {
                remove(&target).map_err(|e| Stop::io(&target, e))?;
            }
        }
    }
    if merged {
        return merge(source, &target, moving, run);
    }
    if moving {
        match fs::rename(source, &target) {
            Ok(()) => {
                if source_is_dir {
                    keep_times_of(&meta, &target);
                }
                run.item_done();
                return Ok(Placed::Done(target));
            }
            Err(error) if error.kind() == io::ErrorKind::CrossesDevices => {}
            Err(error) if is_dir_not_empty(&error) && source_is_dir => {
                // Rename can't merge folders: the items go in one by one.
                return merge(source, &target, true, run);
            }
            Err(error) => return Err(Stop::io(source, error)),
        }
    }
    copy_one(source, &target, run)?;
    if moving && let Err(error) = remove(source) {
        return Err(Stop::Io(source.to_path_buf(), error));
    }
    Ok(Placed::Done(target))
}

/// Two folders become one: `source`'s items go into `target` one by one (copied, or moved),
/// and a moved folder is then removed, empty. The first item that fails is the error.
fn merge(source: &Path, target: &Path, moving: bool, run: &mut Run<'_>) -> Result<Placed, Stop> {
    let entries = fs::read_dir(source)
        .map_err(|e| Stop::io(source, e))?
        .map(|entry| entry.map(|e| e.path()))
        .collect::<io::Result<Vec<_>>>()
        .map_err(|e| Stop::io(source, e))?;
    let (done, failed) = if moving {
        move_into(&entries, target, run)
    } else {
        copy_into(&entries, target, run)
    };
    if run.stopped() {
        return Err(Stop::Cancelled);
    }
    if let Some(failure) = failed.into_iter().next() {
        return Err(Stop::Io(failure.path, failure.error));
    }
    if moving {
        fs::remove_dir(source).map_err(|e| Stop::io(source, e))?;
    } else {
        keep_times(source, target);
    }
    run.item_done();
    Ok(if moving {
        Placed::Done(target.to_owned())
    } else {
        Placed::Merged(done)
    })
}

fn is_dir_not_empty(error: &io::Error) -> bool {
    error.kind() == io::ErrorKind::DirectoryNotEmpty
}

/// Copies one item (file, link or folder tree) to `target`, which doesn't exist.
pub(crate) fn copy_one(source: &Path, target: &Path, run: &mut Run<'_>) -> Result<(), Stop> {
    if run.stopped() {
        return Err(Stop::Cancelled);
    }
    let meta = fs::symlink_metadata(source).map_err(|e| Stop::io(source, e))?;
    let ft = meta.file_type();
    if ft.is_symlink() {
        let link = fs::read_link(source).map_err(|e| Stop::io(source, e))?;
        std::os::unix::fs::symlink(&link, target).map_err(|e| Stop::io(target, e))?;
        run.item_done();
        return Ok(());
    }
    if meta.is_dir() {
        fs::create_dir(target).map_err(|e| Stop::io(target, e))?;
        // A new directory has no conflicts. Propagate cancellation and read errors so a
        // cross-device move can never remove the uncopied remainder of its source.
        for entry in fs::read_dir(source).map_err(|e| Stop::io(source, e))? {
            let entry = entry.map_err(|e| Stop::io(source, e))?;
            copy_one(&entry.path(), &target.join(entry.file_name()), run)?;
        }
        keep_times(source, target);
        run.item_done();
        return Ok(());
    }
    if !ft.is_file() {
        return Err(Stop::io(
            source,
            io::Error::new(io::ErrorKind::Unsupported, "not a regular file"),
        ));
    }
    copy_file(source, target, &meta, run)
}

/// The bytes of a regular file, the permission bits and the times; read back and compared when
/// `verify` is set.
pub fn copy_file(
    source: &Path,
    target: &Path,
    meta: &fs::Metadata,
    run: &mut Run<'_>,
) -> Result<(), Stop> {
    let mut from = File::open(source).map_err(|e| Stop::io(source, e))?;
    let mut to = OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .open(target)
        .map_err(|e| Stop::io(target, e))?;
    let mut buffer = vec![0u8; 1 << 20];
    loop {
        if run.stopped() {
            let _ = fs::remove_file(target);
            return Err(Stop::Cancelled);
        }
        let n = read_some(&mut from, &mut buffer).map_err(|e| Stop::io(source, e))?;
        if n == 0 {
            break;
        }
        to.write_all(&buffer[..n])
            .map_err(|e| Stop::io(target, e))?;
        if let Some(p) = run.progress {
            p.bytes.fetch_add(n as u64, Ordering::Relaxed);
        }
    }
    if run.verify && !verify_same(&mut from, &mut to) {
        let _ = fs::remove_file(target);
        return Err(Stop::io(
            target,
            io::Error::other("the copy does not read back the same"),
        ));
    }
    fs::set_permissions(target, meta.permissions()).map_err(|e| Stop::io(target, e))?;
    keep_times(source, target);
    run.item_done();
    Ok(())
}

fn read_some(from: &mut File, buffer: &mut [u8]) -> io::Result<usize> {
    use std::io::Read as _;
    from.read(buffer)
}

fn verify_same(from: &mut File, to: &mut File) -> bool {
    use std::io::{Read as _, Seek as _};
    let (a, b) = (from, to);
    if a.rewind().is_err() || b.rewind().is_err() {
        return false;
    }
    let (mut buf_a, mut buf_b) = (vec![0u8; 1 << 20], vec![0u8; 1 << 20]);
    loop {
        let n = match a.read(&mut buf_a) {
            Ok(0) => return b.read(&mut buf_b).is_ok_and(|m| m == 0),
            Ok(n) => n,
            Err(_) => return false,
        };
        if b.read_exact(&mut buf_b[..n]).is_err() || buf_a[..n] != buf_b[..n] {
            return false;
        }
    }
}

/// Gives `target` the modification and access times of `source`'s (read now).
fn keep_times(source: &Path, target: &Path) {
    let Ok(meta) = fs::symlink_metadata(source) else {
        // The source is gone (a move): nothing to keep.
        return;
    };
    keep_times_of(&meta, target);
}

fn keep_times_of(meta: &fs::Metadata, target: &Path) {
    let Ok(file) = File::open(target) else {
        return;
    };
    let mut times = fs::FileTimes::new();
    if let Ok(modified) = meta.modified() {
        times = times.set_modified(modified);
    }
    if let Ok(accessed) = meta.accessed() {
        times = times.set_accessed(accessed);
    }
    let _ = file.set_times(times);
}

/// Whether the user can write into `dir` (asked of the file system, not the mode bits: ACLs and
/// read-only mounts count).
pub fn writable(dir: &Path) -> bool {
    use std::os::unix::ffi::OsStrExt as _;
    let Ok(path) = std::ffi::CString::new(dir.as_os_str().as_bytes()) else {
        return false;
    };
    // SAFETY: `path` is a NUL-terminated path; `access` only reads it.
    unsafe { libc::access(path.as_ptr(), libc::W_OK) == 0 }
}

/// The file system `path` is on (`st_dev`), for "the same file system" questions.
pub fn device(path: &Path) -> Option<u64> {
    use std::os::unix::fs::MetadataExt as _;
    fs::metadata(path).ok().map(|m| m.dev())
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Tmp(PathBuf);
    impl Tmp {
        fn new(tag: &str) -> Self {
            let path =
                std::env::temp_dir().join(format!("arke-fsops-{tag}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&path);
            fs::create_dir_all(&path).unwrap();
            Self(path)
        }
        fn path(&self) -> &Path {
            &self.0
        }
    }
    impl Drop for Tmp {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn write(path: &Path, text: &str) {
        fs::write(path, text).unwrap();
    }

    fn list(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(dir)
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    fn run_with(decision: Decision) -> impl FnMut(&Conflict) -> Decision {
        move |_| decision
    }

    #[test]
    fn copies_a_tree_and_keeps_a_link_a_link() {
        let t = Tmp::new("tree");
        let src = t.path().join("src");
        fs::create_dir_all(src.join("sub")).unwrap();
        write(&src.join("a.txt"), "alpha");
        write(&src.join("sub/b.txt"), "beta");
        std::os::unix::fs::symlink("a.txt", src.join("link")).unwrap();
        let dest = t.path().join("dest");
        fs::create_dir(&dest).unwrap();
        let progress = OpProgress::default();
        measure(std::slice::from_ref(&src), &progress);
        // The two folders count as items too.
        assert_eq!(progress.work_total.load(Ordering::Relaxed), 5);
        assert_eq!(progress.bytes_total.load(Ordering::Relaxed), 9);
        let mut decide = run_with(Decision::Replace);
        let mut run = Run {
            decide: &mut decide,
            progress: Some(&progress),
            verify: true,
        };
        let (made, failed) = copy_into(std::slice::from_ref(&src), &dest, &mut run);
        assert!(failed.is_empty(), "{failed:?}");
        assert_eq!(made, vec![dest.join("src")]);
        assert_eq!(fs::read_to_string(dest.join("src/a.txt")).unwrap(), "alpha");
        assert!(
            fs::symlink_metadata(dest.join("src/link"))
                .unwrap()
                .file_type()
                .is_symlink()
        );
        assert_eq!(progress.work_done.load(Ordering::Relaxed), 5);
        assert_eq!(progress.bytes.load(Ordering::Relaxed), 9);
        assert_eq!(list(&t.0), ["dest", "src"]);
    }

    #[test]
    fn conflict_decisions_replace_skip_keep_both_merge() {
        let t = Tmp::new("conflict");
        let src = t.path().join("src");
        fs::create_dir_all(src.join("d")).unwrap();
        write(&src.join("report.txt"), "new");
        write(&src.join("d/x.txt"), "x");
        let dest = t.path().join("dest");
        fs::create_dir_all(dest.join("d")).unwrap();
        write(&dest.join("report.txt"), "old");
        write(&dest.join("d/y.txt"), "y");

        let mut decide = run_with(Decision::Skip);
        let mut run = Run::new(&mut decide);
        let (made, failed) = copy_into(&[src.join("report.txt")], &dest, &mut run);
        assert!(made.is_empty() && failed.is_empty());
        assert_eq!(fs::read_to_string(dest.join("report.txt")).unwrap(), "old");

        let mut decide = run_with(Decision::KeepBoth);
        let mut run = Run::new(&mut decide);
        let (made, _) = copy_into(&[src.join("report.txt")], &dest, &mut run);
        assert_eq!(made, vec![dest.join("report (2).txt")]);
        assert_eq!(
            fs::read_to_string(dest.join("report (2).txt")).unwrap(),
            "new"
        );

        let mut decide = run_with(Decision::Merge);
        let mut run = Run::new(&mut decide);
        let (made, failed) = copy_into(&[src.join("d")], &dest, &mut run);
        assert!(failed.is_empty(), "{failed:?}");
        assert_eq!(made, vec![dest.join("d/x.txt")]);
        assert_eq!(list(&dest.join("d")), ["x.txt", "y.txt"]);

        let mut decide = run_with(Decision::Replace);
        let mut run = Run::new(&mut decide);
        let (made, failed) = copy_into(&[src.join("report.txt")], &dest, &mut run);
        assert!(failed.is_empty(), "{failed:?}");
        assert_eq!(made, vec![dest.join("report.txt")]);
        assert_eq!(fs::read_to_string(dest.join("report.txt")).unwrap(), "new");

        let mut decide = run_with(Decision::Cancel);
        let mut run = Run::new(&mut decide);
        let (made, _) = copy_into(&[src.join("report.txt")], &dest, &mut run);
        assert!(made.is_empty());
    }

    #[test]
    fn a_move_is_a_rename_and_a_folder_can_merge() {
        let t = Tmp::new("move");
        let src = t.path().join("src");
        fs::create_dir_all(src.join("d")).unwrap();
        write(&src.join("d/x.txt"), "x");
        write(&src.join("loose.txt"), "l");
        let dest = t.path().join("dest");
        fs::create_dir_all(dest.join("d")).unwrap();
        write(&dest.join("d/y.txt"), "y");
        let mut decide = run_with(Decision::Merge);
        let mut run = Run::new(&mut decide);
        let (moved, failed) = move_into(&[src.join("d"), src.join("loose.txt")], &dest, &mut run);
        assert!(failed.is_empty(), "{failed:?}");
        assert_eq!(moved, vec![dest.join("d"), dest.join("loose.txt")]);
        assert!(!src.join("d").exists() && !src.join("loose.txt").exists());
        assert_eq!(list(&dest.join("d")), ["x.txt", "y.txt"]);
    }

    #[test]
    fn remove_takes_a_link_not_its_target() {
        let t = Tmp::new("remove");
        let outside = t.path().join("outside");
        fs::create_dir_all(&outside).unwrap();
        write(&outside.join("keep.txt"), "keep");
        let dir = t.path().join("dir");
        fs::create_dir(&dir).unwrap();
        std::os::unix::fs::symlink(&outside, dir.join("link")).unwrap();
        remove(&dir).unwrap();
        assert!(!dir.exists());
        assert!(outside.join("keep.txt").exists());
    }

    #[test]
    fn free_names_count_up_before_the_extension() {
        let t = Tmp::new("free");
        write(&t.path().join("report.txt"), "a");
        write(&t.path().join("report (2).txt"), "b");
        let name = |n: &str| free_target(&t.0.join(n), false).unwrap();
        assert_eq!(name("report.txt"), t.0.join("report (3).txt"));
        assert_eq!(name("other.txt"), t.0.join("other.txt"));
        write(&t.path().join(".hidden"), "");
        assert_eq!(name(".hidden"), t.0.join(".hidden (2)"));
        write(&t.path().join(".hidden (2)"), "");
        assert_eq!(name(".hidden"), t.0.join(".hidden (3)"));
        write(&t.path().join("Folder"), "");
        assert_eq!(name("Folder"), t.0.join("Folder (2)"));
    }

    #[test]
    fn dropped_names_keep_their_bytes_even_on_collision() {
        use std::ffi::OsStr;
        use std::os::unix::ffi::OsStrExt as _;
        let t = Tmp::new("uri-names");
        let raw = OsStr::from_bytes(b"in space-\xff.txt");
        let src = t.0.join(raw);
        let dest = t.0.join("dest");
        fs::create_dir(&dest).unwrap();
        write(&src, "original");
        let mut decide = Always(Some(Decision::KeepBoth));
        let mut run = Run::new(&mut decide);
        for wanted in [raw, OsStr::from_bytes(b"in space-\xff (2).txt")] {
            let (made, failed) = copy_into(std::slice::from_ref(&src), &dest, &mut run);
            assert!(failed.is_empty());
            assert_eq!(made, [dest.join(wanted)]);
            assert_eq!(fs::read(&made[0]).unwrap(), b"original");
        }
        assert_eq!(fs::read(src).unwrap(), b"original");
    }

    #[test]
    fn copying_to_self_preserves_the_original_and_rejects_recursion() {
        let t = Tmp::new("self");
        let folder = t.0.join("docs");
        fs::create_dir(&folder).unwrap();
        write(&folder.join("keep"), "original");
        let mut decide = Always(Some(Decision::Replace));
        let mut run = Run::new(&mut decide);
        let (made, failed) = copy_into(std::slice::from_ref(&folder), &t.0, &mut run);
        assert!(failed.is_empty());
        assert_eq!(made, [t.0.join("docs (2)")]);
        assert_eq!(fs::read(folder.join("keep")).unwrap(), b"original");
        let link = t.0.join("link-to-docs");
        std::os::unix::fs::symlink(&folder, &link).unwrap();
        let (made, failed) = copy_into(std::slice::from_ref(&folder), &link, &mut run);
        assert!(made.is_empty());
        assert_eq!(failed[0].error.kind(), io::ErrorKind::InvalidInput);
        assert!(!folder.join("docs").exists());
    }

    #[test]
    fn stopping_leaves_the_rest_untouched() {
        let t = Tmp::new("stop");
        let src = t.path().join("src");
        fs::create_dir(&src).unwrap();
        for i in 0..5 {
            write(&src.join(format!("{i}.txt")), "abc");
        }
        let dest = t.path().join("dest");
        fs::create_dir(&dest).unwrap();
        let progress = OpProgress::default();
        let mut decide = run_with(Decision::Replace);
        let mut run = Run {
            decide: &mut decide,
            progress: Some(&progress),
            verify: false,
        };
        progress.cancel.store(true, Ordering::Relaxed);
        let (made, _) = copy_into(&[src], &dest, &mut run);
        assert!(made.is_empty());
        assert_eq!(list(&dest), Vec::<String>::new());
    }
}
