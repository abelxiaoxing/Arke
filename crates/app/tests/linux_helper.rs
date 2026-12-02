//! Verifies the file helper's exit status and per-item report across the process boundary.

#![cfg(target_os = "linux")]

use std::error::Error;
use std::fs;
use std::os::unix::fs::PermissionsExt as _;
use std::process::Command;

use arke_platform::linux::elevate::{Bytes, Plan, PlanOp, parse_report, write_plan};

#[test]
fn partial_helper_result_is_not_an_authentication_failure() -> Result<(), Box<dyn Error>> {
    let root = tempfile::tempdir()?;
    let made = root.path().join("new");
    let keep = root.path().join("existing.txt");
    fs::write(&keep, b"keep this")?;
    let plan = Plan::new(vec![
        PlanOp::Mkdir {
            path: Bytes::new(&made),
        },
        PlanOp::Touch {
            path: Bytes::new(&keep),
        },
    ]);
    let (private, path) = write_plan(&plan)?;
    assert_eq!(
        fs::metadata(private.path())?.permissions().mode() & 0o777,
        0o700
    );
    assert_eq!(fs::metadata(&path)?.permissions().mode() & 0o777, 0o600);
    let run = |path: &std::path::Path| {
        Command::new(env!("CARGO_BIN_EXE_arke"))
            .arg("--elevated-helper")
            .arg(path)
            .output()
    };
    let output = run(&path)?;
    assert_eq!(output.status.code(), Some(3));
    let report = parse_report(&output.stdout).ok_or("missing item report")?;
    assert_eq!(report.failures.len(), 1);
    assert_eq!(report.failures[0].path, keep);
    assert!(made.is_dir());
    assert_eq!(fs::read(&keep)?, b"keep this");
    fs::write(&path, b"not a plan")?;
    let malformed = run(&path)?;
    assert_eq!(malformed.status.code(), Some(2));
    assert!(parse_report(&malformed.stdout).is_none());
    Ok(())
}
