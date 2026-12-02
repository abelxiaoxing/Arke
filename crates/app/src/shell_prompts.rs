//! What the Linux shell asks the user from the background thread it works on, in a window of
//! Arke's own: whether to replace a file that is already there, and the password an operation
//! needs the root for. Windows asks through its own dialogs, parented to the owner window; here
//! Arke draws them.
//!
//! A background thread calls [`ask`] and waits. The request goes to the window used last (the
//! one the operation started from, as a rule), which opens [`ShellPromptDialog`]; its answer is
//! the thread's. A window that closes while asking answers "closed", so nothing waits forever.

use std::sync::OnceLock;

use arke_platform::linux::fsops::{Conflict, Decision};
use flume::Sender;
use gpui::{
    AnimationExt, App, ClickEvent, Context, Entity, EventEmitter, FocusHandle, Focusable,
    KeyBinding, Subscription, Window, actions, div, prelude::*,
};
use rust_i18n::t;

use crate::a11y::A11yExt as _;
use crate::controls::Button;
use crate::net_dialog::{button, field, label};
use crate::text_input::{InputEvent, TextInput};
use crate::theme::{self, UiFont as _};

actions!(shell_prompt, [ShellPromptCancel, ShellPromptConfirm]);

const CONTEXT: &str = "ShellPrompt";

/// What the shell asks.
#[derive(Clone, Debug)]
pub(crate) enum Prompt {
    /// A copy or a move met something at the target.
    Conflict(Conflict),
    /// An operation needs the root; the password is the user's, for `sudo` or polkit.
    Password { reason: String },
    /// "Open with" where the desktop has no dialog for it: the applications to choose from.
    ChooseApp {
        name: String,
        apps: Vec<String>,
        /// The file's type, for "always": the sentence names it.
        kind: String,
    },
}

/// What the user answered.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Answer {
    Decision {
        decision: Decision,
        all: bool,
    },
    Password(String),
    /// The application chosen, by its number.
    App(usize, bool),
    /// The window closed, or the dialog was dismissed.
    Closed,
}

struct Request {
    prompt: Prompt,
    reply: Sender<Answer>,
}

static ASKS: OnceLock<Sender<Request>> = OnceLock::new();

/// Routes the shell's questions to the windows. UI thread; once, at startup.
pub(crate) fn start(cx: &mut App) {
    let (tx, rx) = flume::unbounded::<Request>();
    if ASKS.set(tx).is_err() {
        return;
    }
    let executor = cx.foreground_executor();
    let cx = cx.to_async();
    executor
        .spawn(async move {
            while let Ok(request) = rx.recv_async().await {
                // A window that is gone by now drops the sender, which answers "closed".
                cx.update(|cx| route(request, cx));
            }
        })
        .detach();
}

fn route(request: Request, cx: &mut App) -> Option<()> {
    let handle = crate::last_window(cx)?;
    handle
        .update(cx, |workspace, window, cx| {
            workspace.open_prompt(request.prompt, request.reply, window, cx);
        })
        .ok()
}

/// Asks the user, from a background thread, and waits for the answer. Never logs a password.
pub(crate) fn ask(prompt: Prompt) -> Answer {
    let (reply, answers) = flume::bounded(1);
    let Some(asks) = ASKS.get() else {
        return Answer::Closed;
    };
    if asks.send(Request { prompt, reply }).is_err() {
        return Answer::Closed;
    }
    answers.recv().unwrap_or(Answer::Closed)
}

/// The decision for a conflict, from a background thread: [`Decision::Cancel`] when dismissed.
pub(crate) fn decide(conflict: &Conflict) -> Decision {
    match ask(Prompt::Conflict(conflict.clone())) {
        Answer::Decision { decision, .. } => decision,
        _ => Decision::Cancel,
    }
}

/// Decides every conflict with the user, remembering a "for all" answer.
pub(crate) struct AskDecide {
    for_all: Option<Decision>,
}

impl AskDecide {
    pub(crate) const fn new() -> Self {
        Self { for_all: None }
    }
}

impl arke_platform::linux::fsops::Decide for AskDecide {
    fn decide(&mut self, conflict: &Conflict) -> Decision {
        if let Some(decision) = self.for_all {
            return decision;
        }
        match ask(Prompt::Conflict(conflict.clone())) {
            Answer::Decision { decision, all } => {
                if all {
                    self.for_all = Some(decision);
                }
                decision
            }
            _ => Decision::Cancel,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ShellPromptEvent {
    Answered(Answer),
}

/// Arke's dialog for a [`Prompt`]: a conflict's choices, or a password.
pub(crate) struct ShellPromptDialog {
    prompt: Prompt,
    both_dirs: bool,
    all: bool,
    /// "Open with": the choice is to be the default for the type.
    always: bool,
    focus: FocusHandle,
    password: Option<Entity<TextInput>>,
    _input: Option<Subscription>,
}

impl EventEmitter<ShellPromptEvent> for ShellPromptDialog {}

impl Focusable for ShellPromptDialog {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl ShellPromptDialog {
    pub(crate) fn new(prompt: Prompt, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let both_dirs = match &prompt {
            Prompt::Conflict(conflict) => conflict.source_is_dir && conflict.target_is_dir,
            Prompt::Password { .. } | Prompt::ChooseApp { .. } => false,
        };
        let focus = cx.focus_handle();
        let (password, input) = match &prompt {
            Prompt::Password { .. } => {
                let password = cx.new(|cx| {
                    let mut input = TextInput::new("", cx);
                    input.set_masked(true, cx);
                    input
                });
                let input = cx.subscribe_in(&password, window, Self::on_input);
                window.focus(&password.read(cx).focus_handle(cx), cx);
                (Some(password), Some(input))
            }
            Prompt::Conflict(_) | Prompt::ChooseApp { .. } => {
                window.focus(&focus, cx);
                (None, None)
            }
        };
        Self {
            prompt,
            both_dirs,
            all: false,
            always: false,
            focus,
            password,
            _input: input,
        }
    }

    fn on_input(
        &mut self,
        _: &Entity<TextInput>,
        event: &InputEvent,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            InputEvent::Confirm => self.confirm(cx),
            InputEvent::Cancel => self.cancel(cx),
            InputEvent::Changed => {}
        }
    }

    fn answer(&mut self, answer: Answer, cx: &mut Context<Self>) {
        if let Some(password) = &self.password {
            password.update(cx, |input, cx| input.set_text("", cx));
        }
        cx.emit(ShellPromptEvent::Answered(answer));
    }

    fn choose(&mut self, decision: Decision, cx: &mut Context<Self>) {
        let all = self.all;
        self.answer(Answer::Decision { decision, all }, cx);
    }

    fn confirm(&mut self, cx: &mut Context<Self>) {
        let password = self
            .password
            .as_ref()
            .map_or_default(|input| input.read(cx).text().to_owned());
        if password.is_empty() {
            return;
        }
        self.answer(Answer::Password(password), cx);
    }

    fn cancel(&mut self, cx: &mut Context<Self>) {
        match self.prompt {
            Prompt::Conflict(_) => self.answer(
                Answer::Decision {
                    decision: Decision::Cancel,
                    all: false,
                },
                cx,
            ),
            Prompt::Password { .. } | Prompt::ChooseApp { .. } => self.answer(Answer::Closed, cx),
        }
    }

    #[cfg(test)]
    pub(crate) fn choose_for_test(&mut self, decision: Decision, cx: &mut Context<Self>) {
        self.choose(decision, cx);
    }
}

impl ShellPromptDialog {
    /// The frame with its title and text; the rows are the question's.
    fn panel(&self, title: &str, body: &str, cx: &mut Context<Self>) -> gpui::Stateful<gpui::Div> {
        div()
            .id("shell-prompt")
            .a11y(gpui::Role::Dialog, title.to_owned())
            .key_context(CONTEXT)
            .track_focus(&self.focus)
            .on_action(cx.listener(|this, _: &ShellPromptCancel, _, cx| this.cancel(cx)))
            .on_action(cx.listener(|this, _: &ShellPromptConfirm, _, cx| this.confirm(cx)))
            .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .w(theme::scaled_px(420.))
            .p(theme::s_20())
            .flex()
            .flex_col()
            .gap(theme::s_12())
            .rounded(theme::r_12())
            .bg(theme::overlay())
            .shadow(theme::elev_3())
            .ui_font()
            .text_size(theme::fs_14())
            .text_color(theme::text())
            .child(
                div()
                    .text_size(theme::fs_15())
                    .font_weight(theme::FW_STRONG)
                    .child(title.to_owned()),
            )
            .child(div().text_color(theme::text_muted()).child(body.to_owned()))
    }

    /// A conflict's choices: skip, merge (two folders), keep both, replace; and "for all".
    fn choices(&self, cx: &mut Context<Self>) -> gpui::Div {
        let choice = |id: &'static str, text: String, decision, look| {
            button(id, text, look)
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.choose(decision, cx)))
        };
        let merge = self.both_dirs.then(|| {
            choice(
                "shell-prompt-merge",
                t!("prompt.conflict.merge").into_owned(),
                Decision::Merge,
                Button::standard(),
            )
        });
        div()
            .child(
                div().flex().items_center().gap(theme::s_8()).child(
                    div()
                        .id("shell-prompt-all")
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.all = !this.all;
                            cx.notify();
                        }))
                        .child(t!("prompt.conflict.all").into_owned()),
                ),
            )
            .child(
                div()
                    .pt(theme::s_4())
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .justify_end()
                    .gap(theme::s_8())
                    .child(choice(
                        "shell-prompt-skip",
                        t!("prompt.conflict.skip").into_owned(),
                        Decision::Skip,
                        Button::standard(),
                    ))
                    .children(merge)
                    .child(choice(
                        "shell-prompt-keep-both",
                        t!("prompt.conflict.keep_both").into_owned(),
                        Decision::KeepBoth,
                        Button::standard(),
                    ))
                    .child(choice(
                        "shell-prompt-replace",
                        t!("prompt.conflict.replace").into_owned(),
                        Decision::Replace,
                        Button::primary(),
                    )),
            )
    }

    /// The password's input and its buttons.
    fn password_rows(
        password: &Entity<TextInput>,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        div()
            .flex()
            .flex_col()
            .gap(theme::s_12())
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(theme::s_4())
                    .child(label(t!("net.password").into_owned()))
                    .child(field(password, window, cx)),
            )
            .when(crate::a11y::active(), |d| {
                d.child(crate::a11y::end_label_scope())
            })
            .child(
                div()
                    .pt(theme::s_4())
                    .flex()
                    .items_center()
                    .justify_end()
                    .gap(theme::s_8())
                    .child(
                        button(
                            "shell-prompt-cancel",
                            t!("confirm.cancel").into_owned(),
                            Button::standard(),
                        )
                        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.cancel(cx))),
                    )
                    .child(
                        button(
                            "shell-prompt-ok",
                            t!("prompt.password.ok").into_owned(),
                            Button::primary(),
                        )
                        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.confirm(cx))),
                    ),
            )
    }

    /// The applications to choose from.
    fn app_rows(&self, cx: &mut Context<Self>) -> gpui::Stateful<gpui::Div> {
        let Prompt::ChooseApp { apps, kind, .. } = &self.prompt else {
            unreachable!("only the open-with prompt lists applications");
        };
        let always = self.always;
        div()
            .id("shell-prompt-apps")
            .flex()
            .flex_col()
            .gap(theme::s_4())
            .max_h(theme::scaled_px(320.))
            .overflow_scroll()
            .children(apps.iter().enumerate().map(|(index, name)| {
                button("shell-prompt-app", name.clone(), Button::standard()).on_click(cx.listener(
                    move |this, _: &ClickEvent, _, cx| this.answer(Answer::App(index, always), cx),
                ))
            }))
            .child(
                div()
                    .id("shell-prompt-always")
                    .pt(theme::s_4())
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.always = !this.always;
                        cx.notify();
                    }))
                    .child(format!(
                        "{} {}",
                        if always { "☑" } else { "☐" },
                        t!("prompt.choose_app.always", kind = kind)
                    )),
            )
    }
}

impl Render for ShellPromptDialog {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (title, body): (String, String) = match &self.prompt {
            Prompt::Conflict(conflict) => (
                t!("prompt.conflict.title").into_owned(),
                t!(
                    "prompt.conflict.body",
                    source = name_of(&conflict.source),
                    target = conflict.target.display().to_string()
                )
                .into_owned(),
            ),
            Prompt::Password { reason } => {
                (t!("prompt.password.title").into_owned(), reason.clone())
            }
            Prompt::ChooseApp { name, .. } => (
                t!("prompt.choose_app.title").into_owned(),
                t!("prompt.choose_app.body", name = name).into_owned(),
            ),
        };
        let panel = self.panel(&title, &body, cx);
        let panel = match &self.prompt {
            Prompt::Conflict(_) => panel.child(self.choices(cx)),
            Prompt::Password { .. } => panel.child(Self::password_rows(
                self.password
                    .as_ref()
                    .unwrap_or_else(|| unreachable!("a password prompt has an input")),
                window,
                cx,
            )),
            Prompt::ChooseApp { .. } => panel.child(self.app_rows(cx)),
        };
        let veil = div()
            .id("shell-prompt-veil")
            .absolute()
            .inset_0()
            .flex()
            .items_center()
            .justify_center()
            .bg(theme::veil())
            .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(panel);
        veil.with_animation("shell-prompt-appear", crate::motion::enter(), |el, t| {
            crate::motion::slide_in(el, t, 0., 0.)
        })
    }
}

/// A path for a sentence: its name, with the folder when the name alone is vague.
fn name_of(path: &std::path::Path) -> String {
    path.file_name().map_or_else(
        || path.display().to_string(),
        |n| n.to_string_lossy().into_owned(),
    )
}

pub(crate) fn bind_keys(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new("escape", ShellPromptCancel, Some(CONTEXT)),
        KeyBinding::new("enter", ShellPromptConfirm, Some(CONTEXT)),
    ]);
}
