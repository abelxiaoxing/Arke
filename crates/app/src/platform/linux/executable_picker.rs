//! The one-time executable choice in Linux’s “Open with” dialog.

use std::fs;
use std::io;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::process::Command;

use gpui::{App, AppContext as _, PathPromptOptions};
use rust_i18n::t;

/// Prompts for a single local file. The caller owns the chooser throughout: `None` means
/// return to it unchanged, while an error is a message to show there, not a final answer.
pub(crate) fn pick(
    cx: &mut App,
    done: impl FnOnce(Result<Option<PathBuf>, String>, &mut App) + 'static,
) {
    let response = cx.prompt_for_paths(PathPromptOptions {
        files: true,
        directories: false,
        multiple: false,
        prompt: Some(t!("prompt.choose_app.browse").into_owned().into()),
    });
    cx.spawn(async move |cx| {
        let result = match response.await {
            Ok(Ok(None)) => Ok(None),
            Ok(Ok(Some(mut paths))) if paths.len() == 1 => {
                let program = paths.swap_remove(0);
                // Even a local path can be on a slow mount. Don't stat it on the UI thread.
                cx.background_spawn(async move {
                    validate(&program).map(|()| Some(program))
                })
                .await
                .map_err(picker_error)
            }
            // GPUI skips URIs that don't identify local files. An empty selection after
            // acceptance is not the same as cancelling the portal.
            Ok(Ok(Some(_))) => Err(t!("prompt.choose_app.invalid_executable").into_owned()),
            Ok(Err(error)) => Err(picker_error(error)),
            Err(error) => Err(picker_error(error)),
        };
        cx.update(|cx| done(result, cx));
    })
    .detach();
}

fn picker_error(error: impl std::fmt::Display) -> String {
    t!("prompt.choose_app.picker_error", error = error.to_string()).into_owned()
}

fn validate(program: &Path) -> io::Result<()> {
    let invalid = || {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            t!("prompt.choose_app.invalid_executable").into_owned(),
        )
    };
    // Never resolve the user's choice through PATH. Follow symlinks (e.g. /usr/bin/editor),
    // but check the file at the other end, not the link's permissions.
    if !program.is_absolute() {
        return Err(invalid());
    }
    let metadata = fs::metadata(program)?;
    if !metadata.is_file() || metadata.permissions().mode() & 0o111 == 0 {
        return Err(invalid());
    }
    Ok(())
}

fn command(program: &Path, target: &Path) -> io::Result<Command> {
    validate(program)?;
    let mut command = Command::new(program);
    command.arg(target);
    Ok(command)
}

/// Starts exactly `program` with the original filesystem path as one argument. Rechecks the
/// choice at launch; the OS has the final say about permissions and executable format.
pub(super) fn launch(program: &Path, target: &Path) -> io::Result<()> {
    arke_platform::linux::desktop::spawn_detached(&mut command(program, target)?)
}

#[cfg(test)]
mod tests {
    use std::os::unix::ffi::OsStrExt as _;
    use std::os::unix::fs::symlink;

    use super::*;

    #[test]
    fn executable_receives_one_literal_path_argument() {
        let dir = tempfile::tempdir().unwrap();
        let script = dir.path().join("executable");
        fs::write(
            &script,
            b"#!/bin/sh\n[ \"$#\" = 1 ] || exit 1\nprintf %s \"$1\"\n",
        )
        .unwrap();
        fs::set_permissions(&script, fs::Permissions::from_mode(0o700)).unwrap();
        let program = dir.path().join("my app; $(not a command)");
        symlink(&script, &program).unwrap();
        let bytes = b"/some folder/'$HOME'; $(echo wrong) * \xff\n";
        let target = Path::new(std::ffi::OsStr::from_bytes(bytes));
        let output = command(&program, target).unwrap().output().unwrap();
        assert!(output.status.success());
        assert_eq!(output.stdout, bytes);
    }

    #[test]
    fn cannot_launch_a_directory_non_executable_or_path_lookup() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("document");
        fs::write(&file, b"not an executable").unwrap();
        fs::set_permissions(&file, fs::Permissions::from_mode(0o644)).unwrap();
        for invalid in [dir.path(), file.as_path(), Path::new("sh")] {
            assert_eq!(
                launch(invalid, &file).unwrap_err().kind(),
                io::ErrorKind::InvalidInput
            );
        }
        fs::remove_file(&file).unwrap();
        assert_eq!(
            launch(&file, &file).unwrap_err().kind(),
            io::ErrorKind::NotFound
        );
    }

    #[gpui::test]
    async fn cancellation_and_invalid_selections_are_distinct(cx: &mut gpui::TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        for selection in [None, Some(vec![]), Some(vec![dir.path().to_owned()])] {
            let cancelled = selection.is_none();
            let (tx, rx) = flume::bounded(1);
            cx.update(|cx| pick(cx, move |result, _| tx.send(result).unwrap()));
            cx.simulate_path_prompt_response(|options| {
                assert!(options.files && !options.directories && !options.multiple);
                selection
            });
            let result = rx.recv_async().await.unwrap();
            if cancelled {
                assert_eq!(result, Ok(None));
            } else {
                assert!(result.is_err());
            }
        }
    }
}
