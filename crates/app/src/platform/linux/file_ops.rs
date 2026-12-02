//! File operations on Linux: Arke's own engine (`arke_platform::linux::fsops`) and the desktop's
//! Trash (`arke_platform::linux::trash`) under the `Shell`'s file operations, with Arke's progress
//! bar, Arke's conflict dialog ([`crate::shell_prompts`]) and what undoing takes. Windows leaves
//! all of it to `IFileOperation`; here nothing asks or decides but Arke.
//!
//! What can be undone: a deletion to the trash (put back where it was), a copy, a new folder or
//! file (removed again). A move and a permanent deletion can't be, as on Windows.
//!
//! Items the user has no right to write are asked for the password once ([`super::elevate`]) and
//! done by the helper that runs as the root; what still fails is reported by name while the rest
//! is done.

use std::io;
use std::panic::AssertUnwindSafe;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::Ordering;

use arke_core::failure::FailReason;
use std::fs;

use arke_platform::linux::elevate::{Bytes, PlanOp};
use arke_platform::linux::fsops::{self, Failure, Run};
use arke_platform::linux::trash;
use arke_platform::types::{ItemFailure, OpProgress, PutBack, Undo};

use super::real;
use crate::shell::{FileOp, Landing, OpOutcome, SettledOp, ShellError};

/// `Settings::verify_copies`: read every copy back and compare. Set by the app with the settings.
static VERIFY: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub(super) fn verify() -> bool {
    VERIFY.load(Ordering::Relaxed)
}

/// Keeps `Settings::verify_copies` for the threads that copy.
pub(crate) fn set_verify(on: bool) {
    VERIFY.store(on, Ordering::Relaxed);
}

/// Runs `op` to the end or to the stop flag, saying how to undo it where that can be. Background
/// thread: it may ask the user (conflicts, the root's password) through Arke's window.
pub(super) fn run(
    op: &FileOp,
    progress: Option<&Arc<OpProgress>>,
    verify: bool,
) -> (Result<OpOutcome, ShellError>, Option<Undo>) {
    run_with_intent(op, progress, verify, false)
}

/// Runs only the placements the conflict dialog approved, including in an elevated retry.
pub(super) fn run_settled(
    op: &SettledOp,
    progress: &Arc<OpProgress>,
) -> (Result<OpOutcome, ShellError>, Option<Undo>) {
    if !matches!(op.op, FileOp::Copy { .. } | FileOp::Move { .. }) {
        return run(&op.op, Some(progress), verify());
    }
    let verify = verify();
    fsops::measure(op.items.iter().map(|item| real(&item.source)), progress);
    let moving = op.is_move();
    let mut made = Vec::new();
    let mut failed = Vec::new();
    let mut denied = Vec::new();
    let mut decide = fsops::Always(None);
    let mut run = Run {
        decide: &mut decide,
        progress: Some(progress),
        verify,
    };
    for item in &op.items {
        if run.stopped() {
            break;
        }
        let Some(name) = item.source.file_name() else {
            failed.push(Failure {
                path: item.source.clone(),
                error: io::Error::other("no file name"),
            });
            continue;
        };
        let target = item
            .folder
            .join(item.new_name().map_or(name, std::ffi::OsStr::new));
        let collision = reviewed_collision(op, &item.landing, &target);
        let target = real(&target);
        let source = real(&item.source);
        match fsops::transfer_to(&source, &target, moving, collision, &mut run) {
            // Removing the destination cannot restore a file that was overwritten.
            Ok(path) if !moving && item.landing != Landing::Replaces => {
                made.push(arke_core::name::encode_path(&path));
            }
            Ok(_) => {}
            Err(fsops::Stop::Cancelled) => break,
            Err(fsops::Stop::Io(_, error)) if error.kind() == io::ErrorKind::PermissionDenied => {
                denied.push((
                    Failure {
                        path: item.source.clone(),
                        error,
                    },
                    PlanOp::Transfer {
                        source: Bytes::new(&source),
                        target: Bytes::new(&target),
                        moving,
                        collision,
                        verify,
                    },
                ));
            }
            Err(fsops::Stop::Io(_, error)) => failed.push(Failure {
                path: item.source.clone(),
                error,
            }),
        }
    }
    if !denied.is_empty() && !run.stopped() {
        match super::elevate::retry_with_created(&denied) {
            Ok((remaining, created)) => {
                failed.extend(remaining);
                made.extend(created.iter().map(|p| arke_core::name::encode_path(p)));
            }
            Err(reason) => failed.extend(denied.into_iter().map(|(mut f, _)| {
                f.error = io::Error::new(io::ErrorKind::PermissionDenied, reason.clone());
                f
            })),
        }
    }
    if moving && !run.stopped() {
        for path in &op.emptied {
            if let Err(error) = fs::remove_dir(real(path))
                && !matches!(
                    error.kind(),
                    io::ErrorKind::DirectoryNotEmpty | io::ErrorKind::NotFound
                )
            {
                failed.push(Failure {
                    path: path.clone(),
                    error,
                });
            }
        }
    }
    let result = outcome(failed, run.stopped());
    notify_completed(&op.op, &result);
    (result, (!made.is_empty()).then_some(Undo::Remove(made)))
}

/// Replace only the version observed during review; a newly appeared target is not approved.
fn reviewed_collision(op: &SettledOp, landing: &Landing, target: &Path) -> fsops::Collision {
    match landing {
        Landing::Duplicate => fsops::Collision::Number,
        Landing::Replaces => op
            .replaced
            .iter()
            .find(|seen| seen.path == target)
            .and_then(|seen| {
                Some(fsops::Collision::Replace {
                    size: seen.size,
                    modified: seen.modified?,
                })
            })
            .unwrap_or(fsops::Collision::Refuse),
        Landing::Free | Landing::Renamed(_) => fsops::Collision::Refuse,
    }
}

/// New-from-Template is a copy with keep-both conflicts, not an ordinary copy inferred from its
/// source folder. Kept separate from [`run`] so no other caller can acquire that behavior by path.
pub(crate) fn run_template(
    op: &FileOp,
    progress: Option<&Arc<OpProgress>>,
    verify: bool,
) -> (Result<OpOutcome, ShellError>, Option<Undo>) {
    debug_assert!(matches!(op, FileOp::Copy { sources, .. } if sources.len() == 1));
    run_with_intent(op, progress, verify, true)
}

fn run_with_intent(
    op: &FileOp,
    progress: Option<&Arc<OpProgress>>,
    verify: bool,
    template: bool,
) -> (Result<OpOutcome, ShellError>, Option<Undo>) {
    let started =
        std::panic::catch_unwind(AssertUnwindSafe(|| execute(op, progress, verify, template)));
    let done = match started {
        Ok(done) => done,
        Err(_) => (Err(job_crashed()), None),
    };
    notify_completed(op, &done.0);
    done
}

/// Desktop notices are for operations that can outlive their immediate context. Quick creates and
/// renames already have their result selected in the folder; a cancellation already has a notice.
fn notification_text(
    op: &FileOp,
    result: &Result<OpOutcome, ShellError>,
) -> Option<(String, String)> {
    if !op.listed() || matches!(result, Ok(OpOutcome::Cancelled)) {
        return None;
    }
    let count = match op {
        FileOp::Copy { sources, .. } | FileOp::Move { sources, .. } => sources.len(),
        FileOp::Delete { paths, .. } => paths.len(),
        FileOp::RenameMany { items } => items.len(),
        FileOp::Rename { .. } | FileOp::NewFolder { .. } | FileOp::NewFile { .. } => 1,
    };
    let body = match result {
        Ok(OpOutcome::Done) => tn!("ops.state_running", count).into_owned(),
        Ok(OpOutcome::Cancelled) => return None,
        Err(error) => {
            let failed = match error {
                ShellError::Items { failed } => Some(failed.len()),
                ShellError::Stopped { failed, partial } => {
                    Some(failed.len() + usize::from(partial.is_some()))
                }
                _ => None,
            };
            let failure = rust_i18n::t!("ops.state_failed", error = error).into_owned();
            match failed {
                Some(failed) if failed < count => {
                    let done = tn!("ops.state_running", count - failed);
                    format!("{}{}{failure}", done, rust_i18n::t!("ops.separator"))
                }
                _ => failure,
            }
        }
    };
    Some((rust_i18n::t!(op.verb()).into_owned(), body))
}

fn notify_completed(op: &FileOp, result: &Result<OpOutcome, ShellError>) {
    let Some((summary, body)) = notification_text(op, result) else {
        return;
    };
    // Tests use temporary files, never the person's actual desktop notification service.
    #[cfg(not(test))]
    arke_platform::spawn_thread("desktop-notification", move || {
        if let Err(error) = arke_platform::linux::notifications::notify(&summary, &body) {
            log::debug!("desktop notification unavailable: {error}");
        }
    });
    #[cfg(test)]
    let _ = (summary, body);
}

fn job_crashed() -> ShellError {
    ShellError::Io(io::Error::other("the file operation stopped unexpectedly"))
}

fn execute(
    op: &FileOp,
    progress: Option<&Arc<OpProgress>>,
    verify: bool,
    template: bool,
) -> (Result<OpOutcome, ShellError>, Option<Undo>) {
    if let Some(p) = progress {
        for flag in [&p.cancel, &p.queued, &p.verifying] {
            flag.store(false, Ordering::Relaxed);
        }
        for counter in [&p.done, &p.work_done, &p.bytes] {
            counter.store(0, Ordering::Relaxed);
        }
    }
    match op {
        FileOp::Copy { sources, dest } => {
            transfer(false, sources, dest, progress, verify, template)
        }
        FileOp::Move { sources, dest } => transfer(true, sources, dest, progress, verify, false),
        FileOp::Delete { paths, recycle } => delete(paths, *recycle, progress),
        FileOp::Rename { path, new_name } => rename(path, new_name),
        FileOp::RenameMany { items } => rename_many(items),
        FileOp::NewFolder { parent, name } => new_item(parent, name, true),
        FileOp::NewFile { parent, name } => new_item(parent, name, false),
    }
}

fn transfer(
    moving: bool,
    sources: &[PathBuf],
    dest: &Path,
    progress: Option<&Arc<OpProgress>>,
    verify: bool,
    template: bool,
) -> (Result<OpOutcome, ShellError>, Option<Undo>) {
    let sources: Vec<PathBuf> = sources.iter().map(|p| real(p).into_owned()).collect();
    let dest = real(dest).into_owned();
    debug_assert!(!template || (!moving && sources.len() == 1));
    // Only an explicit New-from-Template job creates another document on a name collision.

    if let Some(p) = progress {
        fsops::measure(&sources, p);
        p.verifying.store(verify, Ordering::Relaxed);
    }
    let mut ask = crate::shell_prompts::AskDecide::new();
    let mut keep_both = fsops::Always(Some(fsops::Decision::KeepBoth));
    let decide: &mut dyn fsops::Decide = if template { &mut keep_both } else { &mut ask };
    let mut run = Run {
        decide,
        progress: progress.map(Arc::as_ref),
        verify,
    };
    let (mut made, failed) = if moving {
        fsops::move_into(&sources, &dest, &mut run)
    } else {
        fsops::copy_into(&sources, &dest, &mut run)
    };
    let cancelled = run.stopped();
    // A failure is on the source's side (it can't be read) or on the copy's (it can't be written):
    // the root does the whole item again, which covers both.
    let (failed, elevated) = denied_with_created(failed, |failure| {
        let source = sources
            .iter()
            .find(|s| failure.path.starts_with(s))
            .or_else(|| {
                let name = failure.path.strip_prefix(&dest).ok()?.components().next()?;
                sources
                    .iter()
                    .find(|s| s.file_name() == Some(name.as_os_str()))
            })
            .cloned();
        source.map(|source| {
            if moving {
                PlanOp::Move {
                    source: Bytes::new(&source),
                    dest: Bytes::new(&dest),
                }
            } else if template {
                PlanOp::CopyKeepBoth {
                    source: Bytes::new(&source),
                    dest: Bytes::new(&dest),
                }
            } else {
                PlanOp::Copy {
                    source: Bytes::new(&source),
                    dest: Bytes::new(&dest),
                }
            }
        })
    });
    made.extend(elevated);
    let undo = (!moving && !made.is_empty()).then_some(Undo::Remove(made));
    finish(failed, cancelled, undo)
}

/// Items the user had no right to touch, asked for the root's password once and then done by the
/// helper as the root; `plan` says what to do again for a failed item (`None`: nothing to retry).
fn denied(failed: Vec<Failure>, plan: impl Fn(&Failure) -> Option<PlanOp>) -> Vec<Failure> {
    denied_with_created(failed, plan).0
}

fn denied_with_created(
    failed: Vec<Failure>,
    plan: impl Fn(&Failure) -> Option<PlanOp>,
) -> (Vec<Failure>, Vec<PathBuf>) {
    let (denied, rest): (Vec<Failure>, Vec<Failure>) = failed
        .into_iter()
        .partition(|f| f.error.kind() == io::ErrorKind::PermissionDenied);
    if denied.is_empty() {
        return (rest, Vec::new());
    }
    let mut again = Vec::new();
    let mut without = Vec::new();
    for failure in denied {
        match plan(&failure) {
            Some(op) => again.push((failure, op)),
            None => without.push(failure),
        }
    }
    let mut created = Vec::new();
    if !again.is_empty() {
        match super::elevate::retry_with_created(&again) {
            Ok((still, made)) => {
                without.extend(still);
                created = made;
            }
            Err(reason) => without.extend(again.into_iter().map(|(mut failure, _)| {
                failure.error = io::Error::new(io::ErrorKind::PermissionDenied, reason.clone());
                failure
            })),
        }
    }
    (rest.into_iter().chain(without).collect(), created)
}

fn finish(
    failed: Vec<Failure>,
    cancelled: bool,
    undo: Option<Undo>,
) -> (Result<OpOutcome, ShellError>, Option<Undo>) {
    if !failed.is_empty() {
        return (
            Err(ShellError::Items {
                failed: failures(failed),
            }),
            None,
        );
    }
    (
        Ok(if cancelled {
            OpOutcome::Cancelled
        } else {
            OpOutcome::Done
        }),
        undo,
    )
}

fn delete(
    paths: &[PathBuf],
    recycle: bool,
    progress: Option<&Arc<OpProgress>>,
) -> (Result<OpOutcome, ShellError>, Option<Undo>) {
    let paths: Vec<PathBuf> = paths.iter().map(|p| real(p).into_owned()).collect();
    if let Some(p) = progress {
        p.work_total.store(paths.len() as u64, Ordering::Relaxed);
        p.work_in_bytes.store(false, Ordering::Relaxed);
        p.bytes_total.store(0, Ordering::Relaxed);
    }
    let mut failed = Vec::new();
    let mut back = Vec::new();
    let mut cancelled = false;
    let counter = progress.map(Arc::as_ref);
    for path in &paths {
        if let Some(p) = progress
            && p.cancel.load(Ordering::Relaxed)
        {
            cancelled = true;
            break;
        }
        if recycle {
            match trash::put(path, counter) {
                Ok(item) => back.push(PutBack {
                    now: trash_id(&item),
                    parent: item
                        .original
                        .parent()
                        .map_or_default(arke_core::name::encode_path),
                    name: arke_core::name::encode_name(&item.original),
                }),
                Err(error) => failed.push(Failure {
                    path: path.clone(),
                    error,
                }),
            }
        } else if let Err(error) = fsops::remove(path) {
            failed.push(Failure {
                path: path.clone(),
                error,
            });
        } else if let Some(p) = progress {
            p.done.fetch_add(1, Ordering::Relaxed);
            p.work_done.fetch_add(1, Ordering::Relaxed);
        }
    }
    // The Trash is the file system's: no password makes one where there is none.
    let failed = if recycle {
        failed
    } else {
        denied(failed, |failure| {
            Some(PlanOp::Remove {
                path: Bytes::new(&failure.path),
            })
        })
    };
    let undo = (recycle && !back.is_empty()).then_some(Undo::PutBack(back));
    (outcome(failed, cancelled), undo)
}

fn outcome(failed: Vec<Failure>, cancelled: bool) -> Result<OpOutcome, ShellError> {
    if !failed.is_empty() {
        return Err(ShellError::Items {
            failed: failures(failed),
        });
    }
    Ok(if cancelled {
        OpOutcome::Cancelled
    } else {
        OpOutcome::Done
    })
}

fn rename(path: &Path, new_name: &str) -> (Result<OpOutcome, ShellError>, Option<Undo>) {
    let path = real(path).into_owned();
    let Some(parent) = path.parent() else {
        return (Err(ShellError::Io(io::Error::other("no folder"))), None);
    };
    let target = parent.join(arke_core::name::decode(new_name));
    match fsops::rename_free(&path, &target) {
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => (
            outcome(
                vec![Failure {
                    path: target,
                    error,
                }],
                false,
            ),
            None,
        ),
        Ok(()) => (Ok(OpOutcome::Done), None),
        Err(error) if error.kind() == io::ErrorKind::PermissionDenied => {
            let failure = Failure {
                path: path.clone(),
                error,
            };
            let retry = PlanOp::Rename {
                from: Bytes::new(&path),
                to: Bytes::new(&target),
            };
            match super::elevate::retry(&[(failure, retry)]) {
                Ok(still) if still.is_empty() => (Ok(OpOutcome::Done), None),
                Ok(still) => (
                    Err(ShellError::Items {
                        failed: failures(still),
                    }),
                    None,
                ),
                Err(reason) => (
                    Err(ShellError::Items {
                        failed: vec![ItemFailure {
                            path,
                            reason: FailReason::AccessDenied,
                            detail: reason,
                            holders: Vec::new(),
                        }],
                    }),
                    None,
                ),
            }
        }
        Err(error) => (Err(ShellError::Io(error)), None),
    }
}

fn rename_many(items: &[(PathBuf, String)]) -> (Result<OpOutcome, ShellError>, Option<Undo>) {
    let mut failed = Vec::new();
    for (path, new_name) in items {
        let path = real(path).into_owned();
        let Some(parent) = path.parent() else {
            continue;
        };
        let target = parent.join(arke_core::name::decode(new_name));
        if let Err(error) = fsops::rename_free(&path, &target) {
            failed.push(Failure { path, error });
        }
    }
    (outcome(failed, false), None)
}

fn new_item(
    parent: &Path,
    name: &str,
    folder: bool,
) -> (Result<OpOutcome, ShellError>, Option<Undo>) {
    let parent = real(parent).into_owned();
    let path = parent.join(name);
    let made = if folder {
        fs::create_dir(&path)
    } else {
        fs::File::create(&path).map(drop)
    };
    match made {
        Ok(()) => (Ok(OpOutcome::Done), Some(Undo::Remove(vec![path]))),
        Err(error) if error.kind() == io::ErrorKind::PermissionDenied => {
            let retry = if folder {
                PlanOp::Mkdir {
                    path: Bytes::new(&path),
                }
            } else {
                PlanOp::Touch {
                    path: Bytes::new(&path),
                }
            };
            match super::elevate::retry(&[(
                Failure {
                    path: path.clone(),
                    error,
                },
                retry,
            )]) {
                Ok(still) if still.is_empty() => {
                    (Ok(OpOutcome::Done), Some(Undo::Remove(vec![path])))
                }
                Ok(still) => (
                    Err(ShellError::Items {
                        failed: failures(still),
                    }),
                    None,
                ),
                Err(reason) => (
                    Err(ShellError::Items {
                        failed: vec![ItemFailure {
                            path,
                            reason: FailReason::AccessDenied,
                            detail: reason,
                            holders: Vec::new(),
                        }],
                    }),
                    None,
                ),
            }
        }
        Err(error) => (Err(ShellError::Io(error)), None),
    }
}

/// Undoes what [`run`] said could be: items go back from the trash, copies and new items go
/// away. Background thread.
pub(super) fn undo(
    undo: &Undo,
    progress: Option<&Arc<OpProgress>>,
) -> Result<OpOutcome, ShellError> {
    let started = std::panic::catch_unwind(AssertUnwindSafe(|| undo_inner(undo, progress)));
    started.unwrap_or_else(|_| Err(job_crashed()))
}

fn undo_inner(undo: &Undo, progress: Option<&Arc<OpProgress>>) -> Result<OpOutcome, ShellError> {
    match undo {
        Undo::PutBack(items) => {
            if let Some(p) = progress {
                p.work_total.store(items.len() as u64, Ordering::Relaxed);
                p.work_in_bytes.store(false, Ordering::Relaxed);
            }
            let all = trash::list();
            let mut failed = Vec::new();
            for item in items {
                let original = real(&item.parent).join(arke_core::name::decode(&item.name));
                let found = all
                    .iter()
                    .find(|t| t.original == original && trash_id(t) == item.now);
                let Some(found) = found else {
                    failed.push(Failure {
                        path: original,
                        error: io::Error::new(io::ErrorKind::NotFound, "not in the trash any more"),
                    });
                    continue;
                };
                match trash::restore(found) {
                    Ok(()) => {}
                    Err(trash::RestoreError::Exists(path)) => failed.push(Failure {
                        path,
                        error: io::Error::new(
                            io::ErrorKind::AlreadyExists,
                            "something is at the original place again",
                        ),
                    }),
                    Err(trash::RestoreError::Gone) => failed.push(Failure {
                        path: original,
                        error: io::Error::new(io::ErrorKind::NotFound, "not in the trash any more"),
                    }),
                    Err(trash::RestoreError::Io(error)) => failed.push(Failure {
                        path: original,
                        error,
                    }),
                }
                if let Some(p) = progress {
                    p.done.fetch_add(1, Ordering::Relaxed);
                    p.work_done.fetch_add(1, Ordering::Relaxed);
                }
            }
            outcome(failed, false)
        }
        Undo::Remove(paths) => {
            let paths: Vec<PathBuf> = paths.iter().map(|p| real(p).into_owned()).collect();
            if let Some(p) = progress {
                p.work_total.store(paths.len() as u64, Ordering::Relaxed);
                p.work_in_bytes.store(false, Ordering::Relaxed);
            }
            let mut failed = Vec::new();
            for path in &paths {
                if let Err(error) = fsops::remove(path) {
                    failed.push(Failure {
                        path: path.clone(),
                        error,
                    });
                } else if let Some(p) = progress {
                    p.done.fetch_add(1, Ordering::Relaxed);
                    p.work_done.fetch_add(1, Ordering::Relaxed);
                }
            }
            outcome(
                denied(failed, |failure| {
                    Some(PlanOp::Remove {
                        path: Bytes::new(&failure.path),
                    })
                }),
                false,
            )
        }
    }
}

/// The physical record, not its deletion date: two versions of a file may have been trashed
/// within the same second. Restore and purge must operate on the version the user selected.
pub(super) fn trash_id(item: &trash::TrashItem) -> String {
    arke_core::name::encode(item.dir.join("files").join(&item.name).as_os_str())
}

/// The page can display the first batch before directory sizes in the rest have been read.
pub(super) fn recycle_bin(
    dirs: Vec<PathBuf>,
    found: &mut dyn FnMut(Vec<crate::shell::RecycledItem>) -> bool,
) {
    const BATCH: usize = 32;
    let mut batch = Vec::with_capacity(BATCH);
    for dir in dirs {
        for item in trash::list_in(&dir) {
            batch.push(crate::shell::RecycledItem {
                now: trash_id(&item),
                name: arke_core::name::encode_name(&item.original),
                from: item
                    .original
                    .parent()
                    .map_or_default(arke_core::name::encode_path),
                deleted: item.deleted,
                size: if item.is_dir {
                    trash::size_of(&item.dir.join("files").join(&item.name))
                } else {
                    item.size
                },
                is_dir: item.is_dir,
            });
            if batch.len() == BATCH {
                if !found(batch) {
                    return;
                }
                batch = Vec::with_capacity(BATCH);
            }
        }
    }
    if !batch.is_empty() {
        found(batch);
    }
}

/// The failures in the shell's shape, each with its reason from the user's point of view.
fn failures(failed: Vec<Failure>) -> Vec<ItemFailure> {
    failed
        .into_iter()
        .map(|failure| ItemFailure {
            reason: reason_of(&failure.error),
            detail: failure.error.to_string(),
            path: failure.path,
            holders: Vec::new(),
        })
        .collect()
}

fn reason_of(error: &io::Error) -> FailReason {
    match error.kind() {
        io::ErrorKind::AlreadyExists => FailReason::NameTaken,
        io::ErrorKind::PermissionDenied => FailReason::AccessDenied,
        io::ErrorKind::NotFound => FailReason::Gone,
        io::ErrorKind::StorageFull => FailReason::DiskFull,
        _ => FailReason::Other,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::shell::RecycledItem;

    struct Tmp(PathBuf);
    impl Tmp {
        fn new(tag: &str) -> Self {
            let path =
                std::env::temp_dir().join(format!("arke-fileops-{tag}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&path);
            std::fs::create_dir_all(&path).unwrap();
            Self(path)
        }
    }
    impl Drop for Tmp {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn a_copy_reports_its_undo_and_the_undo_removes_it() {
        let t = Tmp::new("copy");
        std::fs::write(t.0.join("a.txt"), "alpha").unwrap();
        std::fs::create_dir(t.0.join("dest")).unwrap();
        let op = FileOp::Copy {
            sources: vec![t.0.join("a.txt")],
            dest: t.0.join("dest"),
        };
        let (result, undo) = run(&op, None, true);
        assert_eq!(result.unwrap(), OpOutcome::Done);
        assert_eq!(undo, Some(Undo::Remove(vec![t.0.join("dest/a.txt")])));
        assert_eq!(
            std::fs::read_to_string(t.0.join("dest/a.txt")).unwrap(),
            "alpha"
        );
        assert_eq!(undo_inner(&undo.unwrap(), None).unwrap(), OpOutcome::Done);
        assert!(!t.0.join("dest/a.txt").exists());
        assert!(t.0.join("a.txt").exists());
    }

    #[test]
    fn undo_after_an_approved_replacement_leaves_the_destination_in_place() {
        use crate::shell::{Placed, Seen};
        let t = tempfile::tempdir().unwrap();
        let dest = t.path().join("dest");
        let source = t.path().join("report");
        let target = dest.join("report");
        fs::create_dir(&dest).unwrap();
        fs::write(&target, "old").unwrap();
        fs::write(&source, "new").unwrap();
        let seen = fs::metadata(&target).unwrap();
        let mut op = SettledOp::plain(FileOp::Copy {
            sources: vec![source.clone()],
            dest: dest.clone(),
        });
        op.items.push(Placed {
            source,
            folder: dest,
            landing: Landing::Replaces,
        });
        op.replaced.push(Seen {
            path: target.clone(),
            size: seen.len(),
            modified: seen.modified().ok(),
        });
        let (result, undo) = run_settled(&op, &Arc::default());
        assert_eq!(result.unwrap(), OpOutcome::Done);
        assert_eq!(fs::read(target).unwrap(), b"new");
        assert_eq!(undo, None);
    }

    #[test]
    fn a_move_a_rename_and_a_new_folder() {
        let t = Tmp::new("move");
        std::fs::write(t.0.join("m.txt"), "m").unwrap();
        std::fs::create_dir(t.0.join("dest")).unwrap();
        let (result, undo) = run(
            &FileOp::Move {
                sources: vec![t.0.join("m.txt")],
                dest: t.0.join("dest"),
            },
            None,
            false,
        );
        assert_eq!((result.unwrap(), undo), (OpOutcome::Done, None));
        assert!(t.0.join("dest/m.txt").exists() && !t.0.join("m.txt").exists());
        let (result, _) = run(
            &FileOp::Rename {
                path: t.0.join("dest/m.txt"),
                new_name: "n.txt".into(),
            },
            None,
            false,
        );
        assert_eq!(result.unwrap(), OpOutcome::Done);
        let (result, undo) = run(
            &FileOp::NewFolder {
                parent: t.0.clone(),
                name: "fresh".into(),
            },
            None,
            false,
        );
        assert_eq!(result.unwrap(), OpOutcome::Done);
        assert_eq!(undo, Some(Undo::Remove(vec![t.0.join("fresh")])));
        // Renaming onto what is there fails by name, as the shell would say.
        std::fs::write(t.0.join("taken.txt"), "t").unwrap();
        let (result, _) = run(
            &FileOp::Rename {
                path: t.0.join("taken.txt"),
                new_name: "fresh".into(),
            },
            None,
            false,
        );
        assert!(matches!(result, Err(ShellError::Items { .. })));
        assert!(t.0.join("fresh").is_dir());
    }

    #[test]
    fn a_permanent_delete_removes_a_tree() {
        let t = Tmp::new("delete");
        std::fs::create_dir_all(t.0.join("d/inner")).unwrap();
        std::fs::write(t.0.join("d/inner/x.txt"), "x").unwrap();
        let (result, undo) = run(
            &FileOp::Delete {
                paths: vec![t.0.join("d"), t.0.join("missing")],
                recycle: false,
            },
            None,
            false,
        );
        assert!(!t.0.join("d").exists());
        assert_eq!(undo, None);
        match result {
            Err(ShellError::Items { failed }) => {
                assert_eq!(failed.len(), 1);
                assert_eq!(failed[0].reason, FailReason::Gone);
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn a_template_collision_makes_a_numbered_undoable_copy() {
        let t = Tmp::new("template");
        let templates = t.0.join("Templates");
        let dest = t.0.join("Documents");
        std::fs::create_dir(&templates).unwrap();
        std::fs::create_dir(&dest).unwrap();
        std::fs::write(templates.join("report.txt"), "template contents").unwrap();
        std::fs::write(dest.join("report.txt"), "keep me").unwrap();
        let (result, undo) = transfer(
            false,
            &[templates.join("report.txt")],
            &dest,
            None,
            false,
            true,
        );
        assert_eq!(result.unwrap(), OpOutcome::Done);
        assert_eq!(undo, Some(Undo::Remove(vec![dest.join("report (2).txt")])));
        assert_eq!(
            std::fs::read_to_string(dest.join("report (2).txt")).unwrap(),
            "template contents"
        );
        assert_eq!(
            std::fs::read_to_string(dest.join("report.txt")).unwrap(),
            "keep me"
        );
    }

    #[test]
    fn operation_notifications_cover_success_partial_failure_and_failure() {
        let op = FileOp::Copy {
            sources: vec!["a".into(), "b".into(), "c".into()],
            dest: "dest".into(),
        };
        let (summary, body) = notification_text(&op, &Ok(OpOutcome::Done)).unwrap();
        assert_eq!(summary, rust_i18n::t!(op.verb()));
        assert_eq!(body, tn!("ops.state_running", 3));
        let failure = |path: &str| ItemFailure {
            path: path.into(),
            reason: FailReason::Other,
            detail: "no".into(),
            holders: Vec::new(),
        };
        let partial = ShellError::Items {
            failed: vec![failure("a"), failure("b")],
        };
        let expected = rust_i18n::t!("ops.state_failed", error = partial).into_owned();
        let (_, body) = notification_text(&op, &Err(partial)).unwrap();
        assert!(body.starts_with(&*tn!("ops.state_running", 1)));
        assert!(body.contains(&expected));
        let failed = Err(ShellError::Items {
            failed: vec![failure("a")],
        });
        let one = FileOp::Delete {
            paths: vec!["a".into()],
            recycle: false,
        };
        let (_, body) = notification_text(&one, &failed).unwrap();
        assert!(!body.contains(&*tn!("ops.state_running", 0)));
        assert!(notification_text(&op, &Ok(OpOutcome::Cancelled)).is_none());
        assert!(
            notification_text(
                &FileOp::NewFile {
                    parent: "dest".into(),
                    name: "a".into(),
                },
                &Ok(OpOutcome::Done),
            )
            .is_none()
        );
    }

    #[test]
    fn the_trash_lists_in_the_pages_shape() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path();
        fs::create_dir(dir.join("info")).unwrap();
        fs::create_dir(dir.join("files")).unwrap();
        fs::write(dir.join("files/book.1"), "notes").unwrap();
        fs::write(
            dir.join("info/book.1.trashinfo"),
            "[Trash Info]\nPath=/private/docs/book\nDeletionDate=2025-03-04T05:06:07\n",
        )
        .unwrap();
        let mut items: Vec<RecycledItem> = Vec::new();
        recycle_bin(vec![dir.to_path_buf()], &mut |batch| {
            items.extend(batch);
            true
        });
        assert_eq!(items.len(), 1);
        let item = &items[0];
        assert_eq!(item.from.join(&item.name), Path::new("/private/docs/book"));
        assert_eq!(item.now, dir.join("files/book.1").to_str().unwrap());
        assert_eq!(item.size, 5);
    }
}
