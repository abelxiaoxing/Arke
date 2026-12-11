//! What the Linux shell asks the user from the background thread it works on, in a window of
//! Arke's own: whether to replace a file that is already there, and the password an operation
//! needs the root for. Windows asks through its own dialogs, parented to the owner window; here
//! Arke draws them.
//!
//! A background thread calls [`ask`] and waits. The request goes to the window used last (the
//! one the operation started from, as a rule), which opens [`ShellPromptDialog`]; its answer is
//! the thread's. A window that closes while asking answers "closed", so nothing waits forever.

use std::path::PathBuf;
use std::sync::OnceLock;

use arke_platform::linux::fsops::{Conflict, Decision};
use flume::Sender;
use gpui::{
    App, ClickEvent, Context, Entity, EventEmitter, FocusHandle, Focusable, KeyBinding,
    Subscription, Window, actions, div, prelude::*,
};
use rust_i18n::t;

use crate::components::dialog::BUTTONS_CONTEXT;
use crate::components::{
    Button, ButtonSize, ButtonVariant, Checkbox, Dialog, DialogButtons, field,
};
use crate::net_dialog::label;
use crate::text_input::{InputEvent, TextInput};
use crate::theme;

actions!(shell_prompt, [ShellPromptCancel, ShellPromptConfirm]);

const CONTEXT: &str = "ShellPrompt";

/// An installed application, in the same order as the shell's launch candidates.
#[derive(Clone, Debug)]
pub(crate) struct AppChoice {
    pub name: String,
    pub id: String,
    pub program: String,
    pub recommended: bool,
    pub is_default: bool,
}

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
        apps: Vec<AppChoice>,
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
    /// Open once with the executable selected by the user.
    Executable(PathBuf),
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
        // Merge is only consent to combine two directories, never to overwrite a file inside.
        if let Some(decision) = self.for_all
            && (decision != Decision::Merge || conflict.source_is_dir && conflict.target_is_dir)
        {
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
    leaving: bool,
    all: bool,
    /// "Open with": the choice is to be the default for the type.
    always: bool,
    focus: FocusHandle,
    expanded: bool,
    picking: bool,
    picker_error: Option<String>,
    search: Option<Entity<TextInput>>,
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
        let focus = cx.focus_handle();
        let mut search = None;
        let (password, input) = match &prompt {
            Prompt::Password { .. } => {
                let password = cx.new(|cx| {
                    let mut input = TextInput::new("", cx).key_stop();
                    input.set_masked(true, cx);
                    input
                });
                let input = cx.subscribe_in(&password, window, Self::on_input);
                window.focus(&password.focus_handle(cx), cx);
                (Some(password), Some(input))
            }
            Prompt::ChooseApp { .. } => {
                let field = cx.new(|cx| TextInput::new(t!("prompt.choose_app.search").into_owned(), cx).key_stop());
                let input = cx.subscribe_in(&field, window, Self::on_input);
                window.focus(&field.focus_handle(cx), cx);
                search = Some(field);
                (None, Some(input))
            }
            Prompt::Conflict(_) => {
                window.focus(&focus, cx);
                (None, None)
            }
        };
        Self {
            prompt,
            leaving: false,
            all: false,
            always: false,
            focus,
            search,
            expanded: false,
            picking: false,
            picker_error: None,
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
            InputEvent::Changed if self.search.is_some() => cx.notify(),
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
        if let Prompt::ChooseApp { apps, .. } = &self.prompt {
            if let Some(index) = self.app_matches(apps, &self.query(cx)).first() {
                self.answer(Answer::App(*index, self.always), cx);
            }
            return;
        }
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
        if self.leaving {
            return;
        }
        self.leaving = true;
        self.answer(Answer::Closed, cx);
    }
}

impl ShellPromptDialog {
    /// Merge combines two folders; for any other collision the destructive choice is Replace.
    fn choices(&self, conflict: &Conflict, cx: &mut Context<Self>) -> gpui::Div {
        let choice = |id: &'static str, text: String, decision| {
            Button::new(id, text)
                .size(ButtonSize::Regular)
                .key_stop()
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.choose(decision, cx)))
        };
        let resolve = if conflict.source_is_dir && conflict.target_is_dir {
            choice(
                "shell-prompt-merge",
                t!("prompt.conflict.merge").into_owned(),
                Decision::Merge,
            )
            .variant(ButtonVariant::Primary)
        } else {
            choice(
                "shell-prompt-replace",
                t!("prompt.conflict.replace").into_owned(),
                Decision::Replace,
            )
            .variant(ButtonVariant::Danger)
        };
        let dialog = cx.entity().downgrade();
        div()
            .key_context(BUTTONS_CONTEXT)
            .flex()
            .flex_col()
            .gap(theme::s_12())
            .child(
                Checkbox::new(
                    "shell-prompt-all",
                    t!("prompt.conflict.all").into_owned(),
                    self.all,
                )
                .key_stop()
                .on_toggle(move |want, _, cx| {
                    let _ = dialog.update(cx, |this, cx| {
                        this.all = want;
                        cx.notify();
                    });
                }),
            )
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .justify_end()
                    .gap(theme::s_8())
                    .child(Self::cancel_button(cx).size(ButtonSize::Regular).key_stop())
                    .child(choice(
                        "shell-prompt-skip",
                        t!("prompt.conflict.skip").into_owned(),
                        Decision::Skip,
                    ))
                    .child(choice(
                        "shell-prompt-keep-both",
                        t!("prompt.conflict.keep_both").into_owned(),
                        Decision::KeepBoth,
                    ))
                    .child(resolve),
            )
    }

    fn cancel_button(cx: &Context<Self>) -> Button {
        Button::new("shell-prompt-cancel", t!("confirm.cancel").into_owned())
            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.cancel(cx)))
    }

    fn query(&self, cx: &App) -> String {
        self.search.as_ref().expect("chooser has search").read(cx).committed_text()
    }

    /// Sort search hits by exact, prefix, then substring match; keep the desktop's order
    /// within each rank. Return original indices, not positions in the filtered list.
    fn app_matches(&self, apps: &[AppChoice], query: &str) -> Vec<usize> {
        let query = query.trim().to_lowercase();
        if query.is_empty() {
            return apps.iter().enumerate()
                .filter(|(_, app)| self.expanded || app.recommended || app.is_default)
                .map(|(i, _)| i).collect();
        }
        let mut hits: Vec<_> = apps.iter().enumerate().filter_map(|(i, app)| {
            let rank = [&app.name, &app.id, &app.program].into_iter().filter_map(|s| {
                let field = s.to_lowercase();
                if field == query { Some(0) }
                else if field.starts_with(&query) { Some(1) }
                else if field.contains(&query) { Some(2) }
                else { None }
            }).min()?;
            Some((rank, i))
        }).collect();
        hits.sort_unstable();
        hits.into_iter().map(|(_, i)| i).collect()
    }

    fn browse(&mut self, cx: &mut Context<Self>) {
        self.picking = true;
        self.picker_error = None;
        cx.notify();
        let dialog = cx.entity().downgrade();
        cx.defer(move |cx| {
            crate::platform::linux::executable_picker::pick(cx, move |result, cx| {
                let _ = dialog.update(cx, |this, cx| {
                    this.picking = false;
                    if this.leaving { return; }
                    match result {
                        Ok(Some(path)) => this.answer(Answer::Executable(path), cx),
                        Ok(None) => {},
                        Err(message) => this.picker_error = Some(message),
                    }
                    cx.notify();
                });
            });
        });
    }

    fn app_rows(&self, apps: &[AppChoice], kind: &str, window: &mut Window, cx: &mut Context<Self>) -> gpui::Div {
        let dialog = cx.entity().downgrade();
        let search = self.search.as_ref().expect("chooser has search");
        let query = self.query(cx);
        let searching = !query.trim().is_empty();
        let hits = self.app_matches(apps, &query);
        let rows = div().id("shell-prompt-apps")
            .flex().flex_col().gap(theme::s_4()).max_h(theme::scaled_px(224.)).overflow_y_scroll()
            .when(hits.is_empty() && searching, |rows| rows.child(t!("prompt.choose_app.no_results").into_owned()))
            .children(hits.into_iter().map(|index| {
                let app = &apps[index];
                Button::new(("shell-prompt-app", index), app.name.clone())
                    .size(ButtonSize::Regular).key_stop()
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        this.answer(Answer::App(index, this.always), cx);
                    })).into_div().when(app.is_default, |row| {
                        let badge = t!("prompt.choose_app.default").into_owned();
                        row.aria_description(badge.clone()).child(div()
                            .debug_selector(|| "shell-prompt-default".into())
                            .rounded(theme::r_4()).bg(theme::fill_disabled()).px(theme::s_4())
                            .child(badge))
                    })
            }));
        div().flex().flex_col().gap(theme::s_8())
            .child(field(search, window, cx))
            .child(div().key_context(BUTTONS_CONTEXT).flex().flex_col().gap(theme::s_4())
            .child(rows)
            .when(apps.iter().any(|a| !a.recommended && !a.is_default), |body| {
                let text = if self.expanded { t!("prompt.choose_app.collapse") } else { t!("prompt.choose_app.expand") };
                body.child(Button::new("shell-prompt-expand", text.into_owned()).key_stop()
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                        // An explicit disclosure switches from filtering back to browsing.
                        if let Some(search) = &this.search {
                            search.update(cx, |input, cx| input.set_text("", cx));
                        }
                        this.expanded = !this.expanded;
                        cx.notify();
                    })))
            })
            .child(
                Checkbox::new(
                    "shell-prompt-always",
                    t!("prompt.choose_app.always", kind = kind).into_owned(),
                    self.always,
                )
                .key_stop()
                .on_toggle(move |want, _, cx| {
                    let _ = dialog.update(cx, |this, cx| {
                        this.always = want;
                        cx.notify();
                    });
                }),
            ))
            .children(self.picker_error.clone().map(|message| div().text_color(theme::danger()).child(message)))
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
        let panel = Dialog::new("shell-prompt", title)
            .message(body)
            .leaving(self.leaving.then(|| "shell-prompt-leave".into()))
            .focus_scope(&self.focus)
            .key_context(CONTEXT)
            .on_action(cx.listener(|this, _: &ShellPromptCancel, _, cx| this.cancel(cx)))
            .on_action(cx.listener(|this, _: &ShellPromptConfirm, _, cx| this.confirm(cx)));
        match &self.prompt {
            Prompt::Conflict(conflict) => panel.alert(true).child(self.choices(conflict, cx)),
            Prompt::Password { .. } => {
                let Some(password) = &self.password else {
                    unreachable!("a password prompt has an input");
                };
                panel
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
                    .buttons(DialogButtons::new(
                        Self::cancel_button(cx),
                        Button::new("shell-prompt-ok", t!("prompt.password.ok").into_owned())
                            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.confirm(cx))),
                    ))
            }
            Prompt::ChooseApp { apps, kind, .. } => {
                panel.child(self.app_rows(apps, kind, window, cx)).buttons(
                    div()
                        .key_context(BUTTONS_CONTEXT)
                        .flex()
                        .justify_end()
                        .flex_wrap().gap(theme::s_8())
                        .child(Button::new("shell-prompt-browse", t!("prompt.choose_app.browse").into_owned())
                            .size(ButtonSize::Regular).key_stop().disabled(self.picking)
                            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.browse(cx))))
                        .child(Self::cancel_button(cx).size(ButtonSize::Regular).key_stop()),
                )
            }
        }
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
