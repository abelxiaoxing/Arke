//! The dialogs the window opens over its tabs: Arke's own network sign-in and connect dialog, and
//! the password of an archive being extracted (#346), asked for one archive after another when
//! several want one (#407).

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::Arc;

use gpui::{AppContext as _, Context, Entity, Subscription, Window};

use super::{Workspace, reopen_path_after_sign_in};
use crate::archive_password::{ArchivePasswordDialog, ArchivePasswordEvent, PasswordAsk};
use crate::explorer::Explorer;
use crate::motion::Leaving;
use crate::net_dialog::{NetDialog, NetDialogEvent, NetDialogKind};
use crate::settings::SettingsStore;
#[cfg(target_os = "linux")]
use crate::shell_prompts::{Answer, Prompt, ShellPromptDialog, ShellPromptEvent};

/// The window's live dialogs, their exit animations and the operations waiting to ask a question.
#[derive(Default)]
pub(super) struct Dialogs {
    /// Network login/connect dialog.
    net: Option<NetDialogSlot>,
    /// An archive's password, asked when extracting it (#346).
    archive_password: Option<ArchivePasswordSlot>,
    /// Background operations may ask at the same time. Keep each question with its own waiter.
    waiting: VecDeque<Question>,
    /// A cancelled network dialog fading out (it draws itself leaving).
    net_closing: Option<Leaving<Entity<NetDialog>>>,
    /// A cancelled archive password dialog fading out.
    password_closing: Option<Leaving<Entity<ArchivePasswordDialog>>>,
    #[cfg(target_os = "linux")]
    prompt: Option<PromptSlot>,
    #[cfg(target_os = "linux")]
    prompt_closing: Option<Leaving<Entity<ShellPromptDialog>>>,
}

impl Dialogs {
    /// The network dialog to draw: the open one, or a cancelled one fading out.
    pub(super) fn net(&self) -> Option<Entity<NetDialog>> {
        self.net.as_ref().map_or_else(
            || self.net_closing.as_ref().map(|ghost| ghost.value.clone()),
            |slot| Some(slot.dialog.clone()),
        )
    }

    /// The archive password dialog to draw: the open one, or a cancelled one fading out.
    pub(super) fn archive_password(&self) -> Option<Entity<ArchivePasswordDialog>> {
        self.archive_password.as_ref().map_or_else(
            || {
                self.password_closing
                    .as_ref()
                    .map(|ghost| ghost.value.clone())
            },
            |slot| Some(slot.dialog.clone()),
        )
    }

    /// The shell's question (Linux), or its inert exit animation.
    #[cfg(target_os = "linux")]
    pub(super) fn prompt(&self) -> Option<Entity<ShellPromptDialog>> {
        self.prompt.as_ref().map_or_else(
            || {
                self.prompt_closing
                    .as_ref()
                    .map(|ghost| ghost.value.clone())
            },
            |slot| Some(slot.dialog.clone()),
        )
    }

    /// An automatic sign-in must not take focus from a question already on screen.
    #[cfg(target_os = "linux")]
    pub(super) const fn is_open(&self) -> bool {
        self.net.is_some() || self.archive_password.is_some() || self.prompt.is_some()
    }
}

enum Question {
    Archive(Entity<Explorer>, PasswordAsk),
    #[cfg(target_os = "linux")]
    Shell(Prompt, flume::Sender<Answer>),
}

/// An open question of the shell, and the thread waiting for its answer.
#[cfg(target_os = "linux")]
struct PromptSlot {
    dialog: Entity<ShellPromptDialog>,
    reply: flume::Sender<Answer>,
    _events: Subscription,
}

/// Open archive password dialog, and the pane and archive it extracts.
struct ArchivePasswordSlot {
    dialog: Entity<ArchivePasswordDialog>,
    view: Entity<Explorer>,
    archive: PathBuf,
    here: bool,
    _events: Subscription,
}

/// Open network dialog, plus the tab and path to reopen after a successful login.
struct NetDialogSlot {
    dialog: Entity<NetDialog>,
    after: Option<(Entity<Explorer>, PathBuf)>,
    _events: Subscription,
}

impl Workspace {
    /// Route the shell's question to its own waiting thread, even when another operation asks first.
    #[cfg(target_os = "linux")]
    pub(crate) fn open_prompt(
        &mut self,
        prompt: Prompt,
        reply: flume::Sender<Answer>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.ask_question(Question::Shell(prompt, reply), window, cx);
    }

    #[cfg(target_os = "linux")]
    fn on_shell_prompt(
        &mut self,
        _: &Entity<ShellPromptDialog>,
        event: &ShellPromptEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let ShellPromptEvent::Answered(answer) = event;
        let Some(slot) = self.dialogs.prompt.take() else {
            return;
        };
        let _ = slot.reply.send(answer.clone());
        self.focus_active(window, cx);
        if matches!(answer, Answer::Closed) {
            Leaving::start(
                self,
                slot.dialog,
                |this| &mut this.dialogs.prompt_closing,
                cx,
            );
        }
        self.next_question(window, cx);
        cx.notify();
    }

    /// Opens Arke's network login/connect dialog.
    pub(crate) fn open_net_dialog(
        &mut self,
        kind: NetDialogKind,
        after: Option<(Entity<Explorer>, PathBuf)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        #[cfg(target_os = "linux")]
        if self.dialogs.is_open() {
            return;
        }
        let shell = Arc::clone(&self.services.shell);
        let remotes = Arc::clone(&self.services.remotes);
        let dialog = cx.new(|cx| NetDialog::new(kind, shell, remotes, window, cx));
        let events = cx.subscribe_in(&dialog, window, Self::on_net_dialog);
        self.dialogs.net = Some(NetDialogSlot {
            dialog,
            after,
            _events: events,
        });
        cx.notify();
    }

    /// Asks for the password of the archive `view` is extracting; that pane then extracts with it.
    pub(super) fn ask_password(
        &mut self,
        view: &Entity<Explorer>,
        ask: &PasswordAsk,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.ask_question(Question::Archive(view.clone(), ask.clone()), window, cx);
    }

    fn next_question(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(question) = self.dialogs.waiting.pop_front() {
            self.ask_question(question, window, cx);
        }
    }

    fn ask_question(&mut self, question: Question, window: &mut Window, cx: &mut Context<Self>) {
        #[cfg(target_os = "linux")]
        let busy = self.dialogs.is_open();
        #[cfg(not(target_os = "linux"))]
        let busy = self.dialogs.archive_password.is_some();
        if busy {
            self.dialogs.waiting.push_back(question);
            return;
        }
        match question {
            Question::Archive(view, ask) => {
                let name = ask.archive.file_name().map_or_else(
                    || ask.archive.display().to_string(),
                    |n| n.to_string_lossy().into_owned(),
                );
                let dialog = cx.new(|cx| ArchivePasswordDialog::new(name, ask.wrong, window, cx));
                let events = cx.subscribe_in(&dialog, window, Self::on_archive_password);
                self.dialogs.archive_password = Some(ArchivePasswordSlot {
                    dialog,
                    view,
                    archive: ask.archive,
                    here: ask.here,
                    _events: events,
                });
            }
            #[cfg(target_os = "linux")]
            Question::Shell(prompt, reply) => {
                let dialog = cx.new(|cx| ShellPromptDialog::new(prompt, window, cx));
                let events = cx.subscribe_in(&dialog, window, Self::on_shell_prompt);
                self.dialogs.prompt = Some(PromptSlot {
                    dialog,
                    reply,
                    _events: events,
                });
            }
        }
        cx.notify();
    }

    fn on_archive_password(
        &mut self,
        _: &Entity<ArchivePasswordDialog>,
        event: &ArchivePasswordEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(slot) = self.dialogs.archive_password.take() else {
            return;
        };
        self.focus_active(window, cx);
        match event {
            ArchivePasswordEvent::Submit(password) => {
                let password = password.clone();
                slot.view.update(cx, |v, cx| {
                    v.extract_archive(slot.archive, slot.here, Some(password), cx);
                });
            }
            ArchivePasswordEvent::Closed => {
                Leaving::start(
                    self,
                    slot.dialog,
                    |this| &mut this.dialogs.password_closing,
                    cx,
                );
            }
        }
        self.next_question(window, cx);
        cx.notify();
    }

    #[cfg(test)]
    pub(crate) fn archive_password_for_test(&self) -> Option<Entity<ArchivePasswordDialog>> {
        self.dialogs
            .archive_password
            .as_ref()
            .map(|slot| slot.dialog.clone())
    }

    fn on_net_dialog(
        &mut self,
        _: &Entity<NetDialog>,
        event: &NetDialogEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(slot) = self.dialogs.net.take() else {
            return;
        };
        self.focus_active(window, cx);
        #[cfg(target_os = "linux")]
        self.next_question(window, cx);
        match event {
            NetDialogEvent::Closed => {
                Leaving::start(
                    self,
                    slot.dialog.clone(),
                    |this| &mut this.dialogs.net_closing,
                    cx,
                );
            }
            NetDialogEvent::UseSystemDialog => self.system_drive_dialog(true, window, cx),
            NetDialogEvent::Connected => {
                // Reload the sidebar drives and reopen the path in the tab that asked to log in.
                self.reload_all_places(cx);
                if let Some((view, path)) = slot.after {
                    view.update(cx, |v, cx| {
                        v.navigate(path, arke_core::NavKind::New, cx);
                    });
                }
            }
            NetDialogEvent::RemoteConnected {
                place,
                add_to_sidebar,
                credentials_not_saved,
            } => {
                if *add_to_sidebar {
                    let place = place.clone();
                    SettingsStore::global(cx).update(cx, |s, cx| {
                        s.update(|st| st.save_remote_place(place), cx);
                    });
                } else {
                    // Signed in again: keep the saved location's key file up to date.
                    SettingsStore::global(cx).update(cx, |s, cx| {
                        s.update(
                            |st| {
                                if let Some(saved) =
                                    st.remote_places.iter_mut().find(|p| p.url == place.url)
                                {
                                    saved.key_file.clone_from(&place.key_file);
                                }
                            },
                            cx,
                        );
                    });
                }
                // Reopen where sign-in was asked for (that folder, not just the server), or open
                // the new location in the active tab.
                let (view, path) = match slot.after {
                    Some((view, path)) => {
                        #[cfg(target_os = "linux")]
                        if self.locate(&view).is_none()
                            || !matches!(&view.read(cx).error_action, Some(crate::explorer::ErrorAction::Login(asked)) if asked == &path)
                        {
                            // The original pane was closed or navigated elsewhere during sign-in.
                            cx.notify();
                            return;
                        }
                        (view, reopen_path_after_sign_in(path, &place.url))
                    }
                    None => (self.active_view().clone(), place.url.clone()),
                };
                view.update(cx, |v, cx| {
                    v.navigate(path, arke_core::NavKind::New, cx);
                    if cfg!(target_os = "linux") && *credentials_not_saved {
                        v.notice.text = Some(rust_i18n::t!("net.keyring_not_saved").into_owned());
                        cx.notify();
                    }
                });
            }
        }
        cx.notify();
    }

    #[cfg(test)]
    pub(crate) fn net_dialog_for_test(&self) -> Option<Entity<NetDialog>> {
        self.dialogs.net.as_ref().map(|slot| slot.dialog.clone())
    }
}
