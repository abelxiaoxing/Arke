//! Doing what only the root may: a plan of items (`PlanOp`) is run by Arke's own helper
//! (`arke --elevated-helper <plan file>`), as the root, through polkit (`pkexec`, the desktop's
//! own password dialog) where the binary is the system's, else through `sudo` with the password
//! Arke asked for in its window. The helper prints what failed, in the plan's shape.
//!
//! Nothing goes through a shell: the program and its arguments are passed as they are, and the
//! plan is a file only the user and the root can read. What the helper does is fixed: the seven
//! kinds of [`PlanOp`]. Ordinary transfers replace targets only after Arke's dialog;
//! `CopyKeepBoth` is the explicit exception for templates and always chooses a free name.

use std::ffi::OsString;
use std::io::{self, Read as _, Write as _};
use std::os::unix::ffi::{OsStrExt as _, OsStringExt as _};
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use serde::{Deserialize, Serialize};

use super::fsops::{self, Always, Run};

/// A path as the file system has it: bytes, so a name that is no UTF-8 survives the plan.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Bytes(#[serde(with = "serde_bytes")] Vec<u8>);

impl Bytes {
    /// The path as it is.
    pub fn new(path: &Path) -> Self {
        Self(path.as_os_str().as_bytes().to_vec())
    }
    /// The path again.
    pub fn path(&self) -> PathBuf {
        PathBuf::from(OsString::from_vec(self.0.clone()))
    }
}

mod serde_bytes {
    pub(crate) fn serialize<S: serde::Serializer>(bytes: &[u8], s: S) -> Result<S::Ok, S::Error> {
        s.serialize_bytes(bytes)
    }
    pub(crate) fn deserialize<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Vec<u8>, D::Error> {
        serde::Deserialize::deserialize(d)
    }
}

/// One thing for the root to do.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PlanOp {
    /// Copy `source` into the folder `dest`, replacing what is in the way.
    Copy {
        /// What is copied.
        source: Bytes,
        /// The folder it goes into.
        dest: Bytes,
    },
    /// Copy `source` into `dest` under a free name, never replacing an existing item.
    #[serde(rename = "copy_keep_both")]
    CopyKeepBoth {
        /// What is copied.
        source: Bytes,
        /// The folder it goes into.
        dest: Bytes,
    },
    /// Move `source` into the folder `dest`, replacing what is in the way.
    Move {
        /// What is moved.
        source: Bytes,
        /// The folder it goes into.
        dest: Bytes,
    },
    /// Only the denied source and its reviewed destination, not its original top-level job.
    Transfer {
        /// Item whose transfer was denied.
        source: Bytes,
        /// Its settled destination path.
        target: Bytes,
        /// Move, rather than copy.
        moving: bool,
        /// The scope of the user's decision at this name.
        collision: fsops::Collision,
        /// Check the bytes of any data copied.
        verify: bool,
    },
    /// Remove `path` for good.
    Remove {
        /// What goes away.
        path: Bytes,
    },
    /// Rename `from` to `to`.
    Rename {
        /// The item.
        from: Bytes,
        /// Its new path.
        to: Bytes,
    },
    /// Make the folder `path`.
    Mkdir {
        /// The folder.
        path: Bytes,
    },
    /// Make an empty file `path`.
    Touch {
        /// The file.
        path: Bytes,
    },
}

/// Several things, run in order.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Plan {
    /// In order.
    pub ops: Vec<PlanOp>,
}

/// One item's failure in the helper. Preserve errno so callers can distinguish an unsafe name
/// collision from a permission failure without parsing localized messages.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HelperFailure {
    /// Which requested item failed.
    pub path: PathBuf,
    /// Linux errno when known; zero for an error with only a message.
    pub errno: i32,
    /// Reason for the failure, in the helper's own words.
    pub message: String,
}

/// What the helper did. Created paths let a keep-both copy select and undo its actual result.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Report {
    /// Items that failed, with their reasons.
    pub failures: Vec<HelperFailure>,
    /// Copies actually made, under their final names.
    pub created: Vec<PathBuf>,
}

impl Plan {
    /// A plan of `ops`.
    pub fn new(ops: Vec<PlanOp>) -> Self {
        Self { ops }
    }

    /// As JSON, for the plan file.
    pub fn to_json(&self) -> Vec<u8> {
        serde_json::to_vec(self).unwrap_or_else(|_| br#"{"ops":[]}"#.to_vec())
    }

    /// From the plan file's bytes.
    pub fn from_json(bytes: &[u8]) -> Option<Self> {
        serde_json::from_slice(bytes).ok()
    }

    /// Runs the plan here (as whoever this is). Ordinary transfers replace what is in the way;
    /// `CopyKeepBoth` never does. What fails is returned by path with the reason.
    pub fn run(&self) -> Vec<HelperFailure> {
        self.run_report().failures
    }

    fn run_report(&self) -> Report {
        let mut failed = Vec::new();
        let mut created = Vec::new();
        for op in &self.ops {
            let outcome = match op {
                PlanOp::Copy { source, dest } | PlanOp::CopyKeepBoth { source, dest } => {
                    let (source, dest) = (source.path(), dest.path());
                    if dest.is_dir() {
                        let keep_both = matches!(op, PlanOp::CopyKeepBoth { .. });
                        let decision = if keep_both {
                            fsops::Decision::KeepBoth
                        } else {
                            fsops::Decision::Replace
                        };
                        let mut decide = Always(Some(decision));
                        let mut run = Run::new(&mut decide);
                        let (made, failed) = fsops::copy_into(&[source], &dest, &mut run);
                        if keep_both {
                            created.extend(made);
                        }
                        failed.into_iter().next().map_or(Ok(()), |f| Err(f.error))
                    } else {
                        Err(io::Error::other("not a folder"))
                    }
                }
                PlanOp::Move { source, dest } => {
                    let (source, dest) = (source.path(), dest.path());
                    let mut decide = Always(Some(fsops::Decision::Replace));
                    let mut run = Run::new(&mut decide);
                    let (_moved, bad) = fsops::move_into(&[source], &dest, &mut run);
                    bad.into_iter().next().map_or(Ok(()), |f| Err(f.error))
                }
                PlanOp::Transfer {
                    source,
                    target,
                    moving,
                    collision,
                    verify,
                } => {
                    let mut decide = Always(None);
                    let mut run = Run {
                        decide: &mut decide,
                        verify: *verify,
                        progress: None,
                    };
                    match fsops::transfer_to(
                        &source.path(),
                        &target.path(),
                        *moving,
                        *collision,
                        &mut run,
                    ) {
                        Ok(path) => {
                            if !*moving && !matches!(collision, fsops::Collision::Replace { .. }) {
                                created.push(path);
                            }
                            Ok(())
                        }
                        Err(fsops::Stop::Io(_, error)) => Err(error),
                        Err(fsops::Stop::Cancelled) => Err(io::ErrorKind::Interrupted.into()),
                    }
                }
                PlanOp::Remove { path } => fsops::remove(&path.path()),
                PlanOp::Rename { from, to } => fsops::rename_free(&from.path(), &to.path()),
                PlanOp::Mkdir { path } => std::fs::create_dir(path.path()),
                PlanOp::Touch { path } => std::fs::File::create_new(path.path()).map(drop),
            };
            let subject = match op {
                PlanOp::Copy { source, .. }
                | PlanOp::CopyKeepBoth { source, .. }
                | PlanOp::Transfer { source, .. }
                | PlanOp::Move { source, .. } => source.path(),
                PlanOp::Remove { path } | PlanOp::Mkdir { path } | PlanOp::Touch { path } => {
                    path.path()
                }
                PlanOp::Rename { from, .. } => from.path(),
            };
            match outcome {
                Ok(()) => {}
                Err(error) => failed.push(HelperFailure {
                    path: subject,
                    errno: error.raw_os_error().unwrap_or_else(|| {
                        if error.kind() == io::ErrorKind::AlreadyExists {
                            libc::EEXIST
                        } else {
                            0
                        }
                    }),
                    message: error.to_string(),
                }),
            }
        }
        Report {
            failures: failed,
            created,
        }
    }
}

/// Writes the plan where only the user (and the root) can read it: a file of mode 0600 in a
/// folder of the user's own under the runtime directory, else the temp directory.
pub fn write_plan(plan: &Plan) -> io::Result<PathBuf> {
    let base = std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .filter(|p| p.is_dir())
        .unwrap_or_else(std::env::temp_dir);
    let dir = base.join(format!("arke-{}", std::process::id()));
    std::fs::create_dir_all(&dir)?;
    let mut permissions = std::fs::metadata(&dir)?.permissions();
    permissions.set_mode(0o700);
    std::fs::set_permissions(&dir, permissions)?;
    let path = dir.join(format!("plan-{}.json", nanos() % 1_000_000));
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true).mode_0600();
    let mut file = options.open(&path)?;
    file.write_all(&plan.to_json())?;
    Ok(path)
}

fn nanos() -> u128 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos())
}

trait Mode0600 {
    fn mode_0600(&mut self) -> &mut Self;
}

impl Mode0600 for std::fs::OpenOptions {
    fn mode_0600(&mut self) -> &mut Self {
        use std::os::unix::fs::OpenOptionsExt as _;
        self.mode(0o600)
    }
}

/// How it went with the root.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Elevated {
    /// The helper ran; what it printed is the failures, in the plan's shape.
    Done(Vec<u8>),
    /// The user dismissed the password dialog.
    Cancelled,
    /// The password was wrong (sudo): ask again.
    WrongPassword,
    /// There is no way to the root here (no `sudo`, no `pkexec`, not in the sudoers file, the
    /// binary isn't the system's).
    Refused(String),
}

/// Runs `program --elevated-helper <plan>` as the root: through polkit without a password (the
/// desktop's own dialog asks), through `sudo` with one.
pub fn run_as_root(program: &Path, plan: &Path, password: Option<&str>) -> Elevated {
    if is_root() {
        return match run_with_stdin(&mut helper_command(program, plan), Vec::new()) {
            Ok(status) if status.ok => Elevated::Done(status.stdout),
            Ok(status) => Elevated::Refused(status.stderr),
            Err(error) => Elevated::Refused(format!("the helper: {error}")),
        };
    }
    let Some(password) = password else {
        let Some(pkexec) = which("pkexec") else {
            return Elevated::Refused("no pkexec and no password".into());
        };
        let mut command = Command::new(pkexec);
        command.arg(program).arg("--elevated-helper").arg(plan);
        return match run_with_stdin(&mut command, Vec::new()) {
            Ok(status) => polkit_result(status),
            Err(error) => Elevated::Refused(format!("pkexec: {error}")),
        };
    };
    let Some(sudo) = which("sudo") else {
        return Elevated::Refused("sudo is not installed".into());
    };
    let mut command = Command::new(sudo);
    command
        .arg("-S")
        .arg("-p")
        .arg("")
        .arg("--")
        .arg(program)
        .arg("--elevated-helper")
        .arg(plan);
    match run_with_stdin(&mut command, format!("{password}\n").into_bytes()) {
        Ok(status) => sudo_result(status),
        Err(error) => Elevated::Refused(format!("sudo: {error}")),
    }
}

fn helper_command(program: &Path, plan: &Path) -> Command {
    let mut command = Command::new(program);
    command.arg("--elevated-helper").arg(plan);
    command
}

struct Status {
    ok: bool,
    stdout: Vec<u8>,
    stderr: String,
}

fn run_with_stdin(command: &mut Command, input: Vec<u8>) -> io::Result<Status> {
    command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = command.spawn()?;
    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(&input);
    }
    let output = child.wait_with_output()?;
    Ok(Status {
        // Exit 3 is a completed per-item failure report, not an authentication refusal.
        // Retrying it through sudo would replay work that already succeeded.
        ok: output.status.success()
            || (output.status.code() == Some(3) && output.stdout.starts_with(REPORT_MAGIC)),
        stdout: output.stdout,
        stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
    })
}

fn polkit_result(status: Status) -> Elevated {
    if status.ok {
        return Elevated::Done(status.stdout);
    }
    let stderr = status.stderr.to_lowercase();
    if stderr.contains("dismissed") || stderr.contains("cancelled") || stderr.contains("canceled") {
        return Elevated::Cancelled;
    }
    Elevated::Refused(status.stderr.trim().to_owned())
}

fn sudo_result(status: Status) -> Elevated {
    if status.ok {
        return Elevated::Done(status.stdout);
    }
    let stderr = status.stderr.to_lowercase();
    if stderr.contains("incorrect password")
        || stderr.contains("sorry, try again")
        || stderr.contains("no password was provided")
        || stderr.contains("authentication failure")
    {
        return Elevated::WrongPassword;
    }
    Elevated::Refused(status.stderr.trim().to_owned())
}

fn which(name: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path)
        .map(|dir| dir.join(name))
        .find(|candidate| candidate.is_file())
}

/// Whether this process is the root's.
pub fn is_root() -> bool {
    // SAFETY: geteuid has no preconditions.
    unsafe { libc::geteuid() == 0 }
}

/// Reads the remaining per-item records; truncated records are never interpreted as success.
fn parse_failures(mut rest: &[u8]) -> Option<Vec<HelperFailure>> {
    let mut failures = Vec::new();
    while !rest.is_empty() {
        let errno = i32::from_le_bytes(rest.get(..4)?.try_into().ok()?);
        let path_len = u32_at(rest.get(4..8)?)? as usize;
        let msg_len = u32_at(rest.get(8..12)?)? as usize;
        rest = rest.get(12..)?;
        let (path, after) = rest.split_at_checked(path_len)?;
        let (message, after) = after.split_at_checked(msg_len)?;
        failures.push(HelperFailure {
            path: PathBuf::from(OsString::from_vec(path.to_vec())),
            errno,
            message: String::from_utf8_lossy(message).into_owned(),
        });
        rest = after;
    }
    Some(failures)
}

fn u32_at(bytes: &[u8]) -> Option<u32> {
    Some(u32::from_le_bytes(bytes.try_into().ok()?))
}

fn encode_failures(failures: &[HelperFailure], out: &mut Vec<u8>) {
    for failure in failures {
        let path = failure.path.as_os_str().as_bytes();
        let msg = failure.message.as_bytes();
        out.extend_from_slice(&failure.errno.to_le_bytes());
        out.extend_from_slice(&(path.len() as u32).to_le_bytes());
        out.extend_from_slice(&(msg.len() as u32).to_le_bytes());
        out.extend_from_slice(path);
        out.extend_from_slice(msg);
    }
}

const REPORT_MAGIC: &[u8] = b"ARKE3";

/// The helper's output, including the actual names of keep-both copies. Paths remain raw bytes.
pub fn encode_report(report: &Report) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(REPORT_MAGIC);
    out.extend_from_slice(&(report.created.len() as u32).to_le_bytes());
    for path in &report.created {
        let bytes = path.as_os_str().as_bytes();
        out.extend_from_slice(&(bytes.len() as u32).to_le_bytes());
        out.extend_from_slice(bytes);
    }
    encode_failures(&report.failures, &mut out);
    out
}

/// Reads [`encode_report`]. `None` is a malformed reply, not an empty successful operation.
pub fn parse_report(mut output: &[u8]) -> Option<Report> {
    output = output.strip_prefix(REPORT_MAGIC)?;
    let count = u32_at(output.get(..4)?)? as usize;
    output = output.get(4..)?;
    let mut created = Vec::with_capacity(count.min(output.len() / 4));
    for _ in 0..count {
        let len = u32_at(output.get(..4)?)? as usize;
        output = output.get(4..)?;
        let path = output.get(..len)?;
        created.push(PathBuf::from(OsString::from_vec(path.to_vec())));
        output = output.get(len..)?;
    }
    Some(Report {
        failures: parse_failures(output)?,
        created,
    })
}

/// The helper's work: read the plan file, run it, print its report. Returns what to exit with.
pub fn helper(plan: &Path) -> io::Result<i32> {
    let mut bytes = Vec::new();
    std::fs::File::open(plan)?.read_to_end(&mut bytes)?;
    let _ = std::fs::remove_file(plan);
    let Some(plan) = Plan::from_json(&bytes) else {
        return Ok(2);
    };
    let report = plan.run_report();
    let failed = !report.failures.is_empty();
    let stdout = io::stdout();
    let mut out = stdout.lock();
    out.write_all(&encode_report(&report))?;
    Ok(if failed { 3 } else { 0 })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_plan_round_trips_bytes_that_are_no_utf8() {
        let path = PathBuf::from(OsString::from_vec(b"/home/me/\xff\xfe.txt".to_vec()));
        let plan = Plan::new(vec![
            PlanOp::CopyKeepBoth {
                source: Bytes::new(&path),
                dest: Bytes::new(Path::new("/dest")),
            },
            PlanOp::Remove {
                path: Bytes::new(&path),
            },
            PlanOp::Rename {
                from: Bytes::new(Path::new("/a")),
                to: Bytes::new(Path::new("/b")),
            },
        ]);
        let json = plan.to_json();
        assert!(std::str::from_utf8(&json).unwrap().contains("rename"));
        assert_eq!(Plan::from_json(&json), Some(plan));
    }

    #[test]
    fn failures_round_trip_and_a_plan_runs() {
        let dir = std::env::temp_dir().join(format!("arke-elevate-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("dest")).unwrap();
        let file = dir.join("x.txt");
        std::fs::write(&file, "x").unwrap();
        let plan = Plan::new(vec![
            PlanOp::Copy {
                source: Bytes::new(&file),
                dest: Bytes::new(&dir.join("dest")),
            },
            PlanOp::Touch {
                path: Bytes::new(&dir.join("new")),
            },
            PlanOp::Mkdir {
                path: Bytes::new(&dir.join("d")),
            },
            PlanOp::Rename {
                from: Bytes::new(&dir.join("new")),
                to: Bytes::new(&dir.join("renamed")),
            },
            PlanOp::Remove {
                path: Bytes::new(&dir.join("d")),
            },
            PlanOp::Remove {
                path: Bytes::new(&dir.join("nope")),
            },
        ]);
        let failures = plan.run();
        assert_eq!(failures.len(), 1, "{failures:?}");
        assert!(dir.join("dest/x.txt").exists());
        assert!(dir.join("renamed").exists());
        assert!(!dir.join("d").exists());
        let mut encoded = Vec::new();
        encode_failures(&failures, &mut encoded);
        assert_eq!(parse_failures(&encoded), Some(failures));
        assert_eq!(parse_failures(&encoded[..encoded.len() - 1]), None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn keep_both_helper_plan_preserves_an_existing_file_and_reports_the_copy() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("source/report.txt");
        let dest = dir.path().join("dest");
        std::fs::create_dir_all(source.parent().unwrap()).unwrap();
        std::fs::create_dir(&dest).unwrap();
        std::fs::write(&source, "from the template").unwrap();
        std::fs::write(dest.join("report.txt"), "existing document").unwrap();
        let plan = Plan::new(vec![PlanOp::CopyKeepBoth {
            source: Bytes::new(&source),
            dest: Bytes::new(&dest),
        }]);
        let report = plan.run_report();
        assert!(report.failures.is_empty(), "{:?}", report.failures);
        assert_eq!(report.created, [dest.join("report (2).txt")]);
        assert_eq!(
            std::fs::read_to_string(dest.join("report.txt")).unwrap(),
            "existing document"
        );
        assert_eq!(
            std::fs::read_to_string(&report.created[0]).unwrap(),
            "from the template"
        );
        let encoded = encode_report(&report);
        assert_eq!(parse_report(&encoded), Some(report));
    }

    #[test]
    fn a_settled_retry_keeps_the_reviewed_name_and_refuses_a_changed_target() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("source");
        let target = dir.path().join("chosen");
        std::fs::write(&source, "new contents").unwrap();
        std::fs::write(&target, "old").unwrap();
        let seen = target.metadata().unwrap();
        let plan = Plan::new(vec![PlanOp::Transfer {
            source: Bytes::new(&source),
            target: Bytes::new(&target),
            moving: true,
            verify: true,
            collision: fsops::Collision::Replace {
                size: seen.len(),
                modified: seen.modified().unwrap(),
            },
        }]);
        std::fs::write(&target, "something else").unwrap();
        let failed = plan.run();
        assert_eq!(failed.len(), 1);
        assert_eq!(failed[0].errno, libc::EEXIST);
        assert_eq!(std::fs::read(&target).unwrap(), b"something else");
        assert_eq!(std::fs::read(&source).unwrap(), b"new contents");
        std::fs::remove_file(&target).unwrap();
        assert!(plan.run().is_empty());
        assert_eq!(std::fs::read(&target).unwrap(), b"new contents");
        assert!(!source.exists());
    }

    #[test]
    fn elevated_touch_never_truncates_an_existing_file() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("new.txt");
        std::fs::write(&file, "keep").unwrap();
        let plan = Plan::new(vec![PlanOp::Touch {
            path: Bytes::new(&file),
        }]);
        assert_eq!(plan.run().len(), 1);
        assert_eq!(std::fs::read_to_string(file).unwrap(), "keep");
    }
}
