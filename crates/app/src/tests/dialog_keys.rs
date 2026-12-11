//! GPUI tests for the keys of the permanent-delete dialog (`explorer/confirm.rs`): Space presses
//! its button on the release, like a button in Windows, and the dialog owns the keyboard while it
//! is open, even over a rename in progress.

use super::*;

const DIR: &str = if cfg!(windows) { r"C:\d" } else { "/d" };

/// Releases `key`, which `simulate_keystrokes` (a press only) doesn't send.
pub(super) fn release(cx: &mut VisualTestContext, key: &'static str) {
    let keystroke = gpui::Keystroke::parse(key).unwrap();
    cx.update(|window, cx| {
        window.dispatch_event(
            gpui::PlatformInput::KeyUp(gpui::KeyUpEvent { keystroke }),
            cx,
        );
    });
    cx.run_until_parked();
}

/// A folder of `a.txt` and `b.txt`, the cursor on `a.txt`.
fn folder(cx: &mut TestAppContext) -> (Entity<Explorer>, Arc<FakeShell>, &mut VisualTestContext) {
    let fs = FakeFs::new();
    let dir_path = Path::new(DIR);
    fs.insert_dir(dir_path, vec![file("a.txt", 1), file("b.txt", 1)]);
    let shell = Arc::new(FakeShell::default());
    apply_to_fake_fs(&fs, &shell);
    let (view, cx) = setup(cx, Arc::clone(&fs), Arc::clone(&shell), DIR);
    wait_until(cx, &view, "load", loaded(DIR));
    wait_watcher(&fs, dir_path);
    (view, shell, cx)
}

fn asking(view: &Entity<Explorer>, cx: &mut VisualTestContext) -> bool {
    view.update(cx, |v, _| v.confirm_title().is_some())
}

fn quick_look_open(view: &Entity<Explorer>, cx: &mut VisualTestContext) -> bool {
    view.update(cx, |v, _| v.quick_look.open)
}

fn purged_a() -> [FileOp; 1] {
    [FileOp::Delete {
        paths: vec![Path::new(DIR).join("a.txt")],
        recycle: false,
    }]
}

/// Space acts when it is released, not when it goes down (#564): held down, the dialog still asks;
/// a Space that went down before the dialog was there and is released in it does nothing.
#[gpui::test]
fn space_confirms_the_permanent_delete_on_release(cx: &mut TestAppContext) {
    let (view, shell, cx) = folder(cx);
    cx.simulate_keystrokes("down shift-delete");
    assert!(asking(&view, cx), "Shift+Delete asks first");

    // A release with no press in the dialog is not a press of its button.
    release(cx, "space");
    assert!(asking(&view, cx), "a release alone confirms nothing");
    assert!(shell.ops().is_empty());
    assert!(!view.update(cx, |v, _| v.confirm_pressed_for_test()));

    cx.simulate_keystrokes("space");
    cx.run_until_parked();
    assert!(asking(&view, cx), "still asking while Space is down");
    assert!(
        view.update(cx, |v, _| v.confirm_pressed_for_test()),
        "the button is drawn pressed while Space is down"
    );
    assert!(shell.ops().is_empty(), "nothing is deleted on the press");
    assert!(!quick_look_open(&view, cx));

    release(cx, "space");
    wait_until(cx, &view, "purged", |v| names(v) == ["b.txt"]);
    assert!(!asking(&view, cx));
    assert_eq!(shell.ops(), purged_a());
}

/// Enter still acts on the press, like a default button.
#[gpui::test]
fn enter_still_confirms_on_the_press(cx: &mut TestAppContext) {
    let (view, shell, cx) = folder(cx);
    cx.simulate_keystrokes("down shift-delete enter");
    wait_until(cx, &view, "purged", |v| names(v) == ["b.txt"]);
    assert_eq!(shell.ops(), purged_a());
}

/// The dialog opened over a rename in progress takes Space and Enter, and Quick Look behind it
/// hears neither (#565). Ending the rename used to give the focus back to the list.
#[gpui::test]
fn the_dialog_over_a_rename_owns_space(cx: &mut TestAppContext) {
    let (view, shell, cx) = folder(cx);
    cx.simulate_keystrokes("down f2");
    assert!(view.update(cx, |v, _| v.renaming.is_some()), "renaming");
    cx.simulate_keystrokes("shift-delete");
    cx.run_until_parked();
    assert!(asking(&view, cx), "the dialog is open over the rename");

    cx.simulate_keystrokes("space");
    cx.run_until_parked();
    assert!(
        !quick_look_open(&view, cx),
        "Space went to the dialog, not to Quick Look"
    );
    assert!(asking(&view, cx));
    release(cx, "space");
    wait_until(cx, &view, "purged", |v| names(v) == ["b.txt"]);
    assert_eq!(shell.ops(), purged_a());
    assert!(!quick_look_open(&view, cx));
}

/// The same for Enter, and Esc cancels, with Quick Look closed throughout.
#[gpui::test]
fn the_dialog_over_a_rename_owns_enter_and_escape(cx: &mut TestAppContext) {
    let (view, shell, cx) = folder(cx);
    cx.simulate_keystrokes("down f2 shift-delete");
    cx.run_until_parked();
    assert!(asking(&view, cx));
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert!(!asking(&view, cx), "Esc cancels the dialog");
    assert!(shell.ops().is_empty());
    assert!(!quick_look_open(&view, cx));

    cx.simulate_keystrokes("f2 shift-delete");
    cx.run_until_parked();
    assert!(asking(&view, cx));
    cx.simulate_keystrokes("enter");
    wait_until(cx, &view, "purged", |v| names(v) == ["b.txt"]);
    assert_eq!(shell.ops(), purged_a());
    assert!(!quick_look_open(&view, cx));
}

/// Y confirms the permanent delete and N cancels it, like the access keys of Explorer's dialog
/// (#603).
#[gpui::test]
fn y_confirms_and_n_cancels_the_permanent_delete(cx: &mut TestAppContext) {
    let (view, shell, cx) = folder(cx);
    cx.simulate_keystrokes("down shift-delete n");
    cx.run_until_parked();
    assert!(shell.ops().is_empty(), "N deletes nothing");
    wait_until(cx, &view, "closed", |v| v.confirm_title().is_none());

    cx.simulate_keystrokes("shift-delete y");
    wait_until(cx, &view, "purged", |v| names(v) == ["b.txt"]);
    assert_eq!(shell.ops(), purged_a());
}

#[cfg(target_os = "linux")]
mod shell {
    use arke_platform::linux::fsops::{Conflict, Decision};

    use super::*;
    use crate::shell_prompts::{Answer, AppChoice, Prompt};

    fn open(cx: &mut TestAppContext) -> (Entity<Workspace>, &mut VisualTestContext) {
        let fs = FakeFs::new();
        fs.insert_dir(DIR, vec![file("a.txt", 1)]);
        let (workspace, cx) = setup_workspace(cx, fs, DIR);
        let view = workspace.update(cx, |ws, _| ws.active_view().clone());
        wait_until(cx, &view, "load", loaded(DIR));
        (workspace, cx)
    }

    fn ask(
        ws: &Entity<Workspace>,
        cx: &mut VisualTestContext,
        question: Prompt,
    ) -> flume::Receiver<Answer> {
        let (reply, answer) = flume::bounded(1);
        cx.update(|window, cx| {
            ws.update(cx, |ws, cx| ws.open_prompt(question, reply, window, cx));
        });
        cx.run_until_parked();
        answer
    }

    #[gpui::test]
    fn queued_conflict_waits_for_the_password_and_answers_its_own_job(cx: &mut TestAppContext) {
        let (ws, cx) = open(cx);
        let password = ask(
            &ws,
            cx,
            Prompt::Password {
                reason: "Copy".into(),
            },
        );
        let conflict = ask(
            &ws,
            cx,
            Prompt::Conflict(Conflict {
                source: "/a/docs".into(),
                target: "/b/docs".into(),
                source_is_dir: true,
                target_is_dir: true,
            }),
        );
        cx.simulate_keystrokes("enter");
        assert_eq!(password.try_recv(), Err(flume::TryRecvError::Empty));
        cx.simulate_input("typed secret");
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        assert_eq!(
            password.try_recv(),
            Ok(Answer::Password("typed secret".into()))
        );
        cx.simulate_keystrokes("enter");
        assert_eq!(conflict.try_recv(), Err(flume::TryRecvError::Empty));
        assert!(cx.debug_bounds("shell-prompt-replace").is_none());
        cx.simulate_keystrokes("tab enter");
        release(cx, "enter");
        click_drawn(cx, "shell-prompt-merge");
        assert_eq!(
            conflict.try_recv(),
            Ok(Answer::Decision {
                decision: Decision::Merge,
                all: true,
            })
        );
    }

    fn applications() -> Prompt {
        let app = |name: &str, id: &str, program: &str, recommended, is_default| AppChoice {
            name: name.into(), id: id.into(), program: program.into(), recommended, is_default,
        };
        Prompt::ChooseApp {
            name: "README.md".into(),
            kind: "text/markdown".into(),
            apps: vec![
                app("Decode", "decode.desktop", "decode", true, true),
                app("Viewer", "viewer.desktop", "preview", true, false),
                app("Visual Studio Code", "com.vendor.studio.desktop", "code", false, false),
            ],
        }
    }

    #[gpui::test]
    fn cancel_discards_the_password_and_open_with_returns_the_chosen_app(cx: &mut TestAppContext) {
        let (ws, cx) = open(cx);
        let password = ask(
            &ws,
            cx,
            Prompt::Password {
                reason: "Copy".into(),
            },
        );
        cx.simulate_input("discard me");
        cx.simulate_keystrokes("tab enter");
        release(cx, "enter");
        assert_eq!(password.try_recv(), Ok(Answer::Closed));
        let chooser = ask(&ws, cx, applications());
        assert!(cx.debug_bounds("shell-prompt-default").is_some());
        assert!(cx.debug_bounds("shell-prompt-app-0").is_some());
        assert!(cx.debug_bounds("shell-prompt-app-1").is_some());
        assert!(cx.debug_bounds("shell-prompt-app-2").is_none());
        click_drawn(cx, "shell-prompt-expand");
        assert!(cx.debug_bounds("shell-prompt-app-2").is_some());
        click_drawn(cx, "shell-prompt-expand");
        assert!(cx.debug_bounds("shell-prompt-app-2").is_none());
        click_drawn(cx, "shell-prompt-always");
        click_drawn(cx, "shell-prompt-app-1");
        assert_eq!(chooser.try_recv(), Ok(Answer::App(1, true)));
    }

    #[gpui::test]
    fn open_with_searches_collapsed_apps_and_opens_best_hit_once(cx: &mut TestAppContext) {
        let (ws, cx) = open(cx);
        for query in ["CODE", "visual studio", "vendor.studio"] {
            let chooser = ask(&ws, cx, applications());
            // No click: the search field already owns the keyboard. An exact executable
            // match must beat a substring of a recommended name (Decode).
            cx.simulate_input(query);
            cx.run_until_parked();
            assert!(cx.debug_bounds("shell-prompt-app-2").is_some());
            cx.simulate_keystrokes("enter");
            cx.run_until_parked();
            assert_eq!(chooser.try_recv(), Ok(Answer::App(2, false)));
        }
    }

    #[gpui::test]
    fn open_with_no_matches_does_not_open_an_app_and_escape_cancels(cx: &mut TestAppContext) {
        let (ws, cx) = open(cx);
        let chooser = ask(&ws, cx, applications());
        cx.simulate_input("uninstalled editor");
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        assert_eq!(chooser.try_recv(), Err(flume::TryRecvError::Empty));
        assert!(cx.debug_bounds("shell-prompt-browse").is_some());
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        assert_eq!(chooser.try_recv(), Ok(Answer::Closed));
    }
}
