//! Asking for the root. The items a file operation had no right to are done again by the helper
//! as the root, after one password: through polkit first (the desktop's own dialog) where Arke is
//! the system's own; else Arke asks in its window and `sudo` runs the helper. A wrong password is
//! asked again (twice), a dismissed dialog leaves the items failed with that reason.
//!
//! The password lives only in the dialog's input and the one `sudo` call: never logged, never
//! saved, not copyable.

use std::io;
use std::path::{Path, PathBuf};

use arke_platform::linux::elevate::{self, Elevated, Plan, PlanOp};
use arke_platform::linux::fsops::Failure;
use rust_i18n::t;

use crate::shell_prompts::{Answer, Prompt};

/// Does `again` as the root; what still fails comes back as failures, `Err` when the root was
/// not to be had (then every item failed for that reason). Background thread: asks the user.
pub(super) fn retry(again: &[(Failure, PlanOp)]) -> Result<Vec<Failure>, String> {
    retry_with_created(again).map(|(failed, _)| failed)
}

/// A keep-both copy needs the path the root actually made: its numbered name may differ from the
/// source. Ordinary plans have no created paths, preserving their existing result exactly.
pub(super) fn retry_with_created(
    again: &[(Failure, PlanOp)],
) -> Result<(Vec<Failure>, Vec<PathBuf>), String> {
    let plan = Plan::new(again.iter().map(|(_, op)| op.clone()).collect());
    let plan_path = elevate::write_plan(&plan).map_err(|e| e.to_string())?;
    let program = std::env::current_exe().map_err(|e| e.to_string())?;
    let first = again[0]
        .0
        .path
        .file_name()
        .map_or_default(|n| n.to_string_lossy().into_owned());
    let result = ask_and_run(&program, &plan_path, first, again.len());
    let _ = std::fs::remove_file(&plan_path);
    match result {
        Elevated::Done(output) => {
            let report =
                elevate::parse_report(&output).ok_or_else(|| t!("ops.crashed").into_owned())?;
            let failed = report
                .failures
                .into_iter()
                .map(|failure| Failure {
                    path: arke_core::name::encode_path(&failure.path),
                    error: io::Error::new(
                        if failure.errno == 0 {
                            io::ErrorKind::Other
                        } else {
                            io::Error::from_raw_os_error(failure.errno).kind()
                        },
                        failure.message,
                    ),
                })
                .collect();
            Ok((failed, report.created))
        }
        Elevated::Cancelled => Err(t!("prompt.password.cancelled").into_owned()),
        Elevated::WrongPassword => Err(t!("prompt.password.wrong").into_owned()),
        Elevated::Refused(reason) => Err(reason),
    }
}

fn ask_and_run(program: &Path, plan: &Path, first: String, count: usize) -> Elevated {
    // Polkit asks in the desktop's own dialog, or this is the root already.
    let mut result = elevate::run_as_root(program, plan, None);
    if !matches!(result, Elevated::Refused(_)) {
        return result;
    }
    let mut wrong = false;
    for _ in 0..3 {
        let reason = if wrong {
            t!("prompt.password.wrong").into_owned()
        } else {
            t!("prompt.password.reason", name = first, count = count).into_owned()
        };
        let answer = crate::shell_prompts::ask(Prompt::Password { reason });
        let Answer::Password(password) = answer else {
            return Elevated::Cancelled;
        };
        result = elevate::run_as_root(program, plan, Some(&password));
        match result {
            Elevated::WrongPassword => wrong = true,
            other => return other,
        }
    }
    result
}
