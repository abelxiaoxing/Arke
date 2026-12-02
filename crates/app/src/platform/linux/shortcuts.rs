//! The desktop's global shortcut for opening Arke. Only the first instance follows the opt-in.
//! A private bus connection per session also releases in-flight portal requests on disconnect,
//! including if the setting changes before CreateSession has returned a session we can close.

use std::cell::Cell;
use std::collections::HashMap;
use std::rc::Rc;
use std::time::{Duration, Instant};

use ashpd::desktop::global_shortcuts::{
    Activated, BindShortcutsOptions, GlobalShortcuts, ListShortcutsOptions, NewShortcut, Shortcut,
};
use ashpd::desktop::{CreateSessionOptions, ResponseError, Session};
use ashpd::{Error, PortalError};
use futures_lite::{StreamExt as _, future};
use gpui::{App, Entity, Global};
use zbus::Connection;
use zbus::zvariant::{self, OwnedObjectPath, Value};

use crate::explorer::Services;
use crate::settings::SettingsStore;

const OPEN: &str = "open";
const DESKTOP: &str = "org.freedesktop.portal.Desktop";
const OBJECT: &str = "/org/freedesktop/portal/desktop";

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Status {
    Off,
    Pending,
    /// The trigger the desktop actually chose; empty on desktops with a manual compositor bind.
    Active(String),
    Refused,
    Unavailable,
}

impl Global for Status {}

pub(crate) fn status(cx: &App) -> &Status {
    cx.try_global::<Status>().unwrap_or(&Status::Off)
}

fn set_status(next: Status, cx: &mut App) {
    if *status(cx) != next {
        cx.set_global(next);
        cx.refresh_windows();
    }
}

#[derive(Clone, Copy)]
enum Command {
    Enable(u64),
    Disable,
    Quit,
}

enum Event {
    Status(Status),
    Open,
}

struct Events<'a> {
    tx: &'a flume::Sender<(u64, Event)>,
    generation: u64,
}

impl Events<'_> {
    async fn send(&self, event: Event) {
        let _ = self.tx.send_async((self.generation, event)).await;
    }
}

/// Applies the loaded setting once and then only when the switch changes. No portal probing or
/// registration while off. The worker owns at most one session, even through rapid toggles.
pub(crate) fn follow(store: &Entity<SettingsStore>, services: &Services, cx: &mut App) {
    if cfg!(test) {
        return;
    }
    let (commands, changes) = flume::unbounded();
    let (events, input) = flume::bounded(8);
    let mut worker = Some(cx.background_executor().spawn(supervise(changes, events)));
    let revision = Rc::new(Cell::new(0));
    let current = Rc::clone(&revision);
    let services = services.clone();
    cx.spawn(async move |cx| {
        while let Ok((generation, event)) = input.recv_async().await {
            if generation == current.get() {
                cx.update(|cx| match event {
                    Event::Status(next) => set_status(next, cx),
                    Event::Open => {
                        // GPUI takes an activation token at process startup only, not when
                        // activating a running window. Use the resident Open path as-is.
                        crate::open_fresh(cx, &services, Instant::now());
                    }
                });
            }
        }
    })
    .detach();

    let running = Rc::clone(&revision);
    let control = commands.clone();
    let mut enabled = false;
    let mut apply = move |store: Entity<SettingsStore>, cx: &mut App| {
        let store = store.read(cx);
        if !store.loaded || enabled == store.settings.win_e_opens_arke {
            return;
        }
        enabled = store.settings.win_e_opens_arke;
        let generation = running.get() + 1;
        running.set(generation);
        let (command, next) = if enabled {
            (Command::Enable(generation), Status::Pending)
        } else {
            (Command::Disable, Status::Off)
        };
        set_status(next, cx);
        let _ = control.send(command);
    };
    apply(store.clone(), cx);
    cx.observe(store, apply).detach();
    cx.on_app_quit(move |_| {
        revision.set(revision.get() + 1);
        let _ = commands.send(Command::Quit);
        let worker = worker.take();
        async move {
            if let Some(worker) = worker {
                worker.await;
            }
        }
    })
    .detach();
}

async fn supervise(changes: flume::Receiver<Command>, output: flume::Sender<(u64, Event)>) {
    let next = || async { changes.recv_async().await.unwrap_or(Command::Quit) };
    let mut command = next().await;
    loop {
        let generation = match command {
            Command::Quit => return,
            Command::Disable => {
                command = next().await;
                continue;
            }
            Command::Enable(generation) => generation,
        };
        let events = Events {
            tx: &output,
            generation,
        };
        let mut session = None;
        let mut connection = None;
        command = future::or(next(), async {
            let result = listen(&mut connection, &mut session, &events).await;
            let status = result.unwrap_or_else(|err| {
                log::info!("Global shortcut: {err}");
                error_status(&err)
            });
            events.send(Event::Status(status)).await;
            Command::Disable
        })
        .await;
        // Do not process the next Enable until the old session (and its permission dialog) is
        // gone. Disconnect also cancels a request made before a session handle was available.
        if let Some(session) = session
            && let Err(err) = session.close().await
        {
            log::debug!("Global shortcut session already closed or unavailable: {err}");
        }
        if let Some(connection) = connection {
            let _ = connection.close().await;
        }
    }
}

fn error_status(error: &Error) -> Status {
    match error {
        Error::Response(ResponseError::Cancelled)
        | Error::Portal(PortalError::NotAllowed(_) | PortalError::Cancelled(_)) => Status::Refused,
        Error::Portal(PortalError::ZBus(err)) | Error::Zbus(err) => match err {
            zbus::Error::MethodError(name, _, _)
                if name.as_str() == "org.freedesktop.DBus.Error.AccessDenied" =>
            {
                Status::Refused
            }
            zbus::Error::FDO(err) if matches!(**err, zbus::fdo::Error::AccessDenied(_)) => {
                Status::Refused
            }
            _ => Status::Unavailable,
        },
        _ => Status::Unavailable,
    }
}

async fn listen(
    connection: &mut Option<Connection>,
    session: &mut Option<Session<GlobalShortcuts>>,
    events: &Events<'_>,
) -> Result<Status, Error> {
    // The timeout is for method replies, not interaction: the portal acknowledges a method
    // immediately and sends Request.Response independently when the user finishes.
    let bus = connection.insert(
        zbus::connection::Builder::session()?
            .method_timeout(Duration::from_secs(5))
            .build()
            .await?,
    );
    if !ashpd::is_sandboxed() {
        register_host(bus).await?;
    }
    let portal = GlobalShortcuts::with_connection(bus.clone()).await?;
    let mut owner = portal.receive_owner_changed().await?;
    future::or(
        async {
            let _ = owner.next().await;
            Ok(Status::Unavailable)
        },
        async {
            let session = session.insert(
                portal
                    .create_session(CreateSessionOptions::default())
                    .await?,
            );
            let mut closed = std::pin::pin!(session.receive_closed().await?);
            future::or(
                async {
                    Ok(if closed.next().await.is_some() {
                        Status::Refused
                    } else {
                        Status::Unavailable
                    })
                },
                bind_and_listen(&portal, session, events),
            )
            .await
        },
    )
    .await
}

/// Host portals may not infer any app ID for terminal launches. Register the desktop entry's
/// actual basename (ashpd::AppID accepts reverse-DNS IDs only) before the first portal call.
/// Older frontends without Registry use the identity provided by their own launcher instead.
async fn register_host(bus: &Connection) -> Result<(), zbus::Error> {
    let options = HashMap::<&str, Value<'_>>::new();
    match bus
        .call_method(
            Some(DESKTOP),
            OBJECT,
            Some("org.freedesktop.host.portal.Registry"),
            "Register",
            &("arke", options),
        )
        .await
    {
        Ok(_) => Ok(()),
        Err(zbus::Error::MethodError(name, _, _))
            if matches!(
                name.as_str(),
                "org.freedesktop.DBus.Error.UnknownMethod"
                    | "org.freedesktop.DBus.Error.UnknownInterface"
            ) =>
        {
            Ok(())
        }
        Err(err) => Err(err),
    }
}

async fn bind_and_listen(
    portal: &GlobalShortcuts,
    session: &Session<GlobalShortcuts>,
    events: &Events<'_>,
) -> Result<Status, Error> {
    // Session serializes as its object path; ashpd 0.13 does not expose that path directly.
    let context = zvariant::serialized::Context::new_dbus(zvariant::LE, 0);
    let (path, _) = zvariant::to_bytes(context, session)?.deserialize::<OwnedObjectPath>()?;
    let mut activated = std::pin::pin!(portal.receive_activated().await?);
    // GNOME indicates an unassigned shortcut by omitting trigger_description. ashpd 0.13's
    // typed ShortcutsChanged stream silently drops that signal because the field is mandatory.
    let mut changed = portal.receive_signal("ShortcutsChanged").await?;
    let listed = portal
        .list_shortcuts(session, ListShortcutsOptions::default())
        .await?
        .response()?;
    let initial = if let Some(trigger) = trigger(listed.shortcuts()) {
        // A restored grant is already live on this session. Do not prompt at every launch.
        Status::Active(trigger.to_owned())
    } else {
        let open = NewShortcut::new(OPEN, rust_i18n::t!("linux_shortcut_open"))
            .preferred_trigger("LOGO+e");
        let bound = portal
            .bind_shortcuts(session, &[open], None, BindShortcutsOptions::default())
            .await?
            .response()?;
        let Some(trigger) = trigger(bound.shortcuts()) else {
            // Even a successful response can grant only a subset of the requested actions.
            return Ok(Status::Refused);
        };
        Status::Active(trigger.to_owned())
    };
    events.send(Event::Status(initial)).await;
    loop {
        let event = future::or(async { Ok(changed.next().await) }, async {
            Err(activated.next().await)
        })
        .await;
        match event {
            Ok(Some(message)) => match changed_status(&message, &path)? {
                None => {}
                Some(Status::Refused) => return Ok(Status::Refused),
                Some(status) => events.send(Event::Status(status)).await,
            },
            Err(Some(activation)) if is_our_activation(&path, &activation) => {
                events.send(Event::Open).await;
            }
            Ok(None) | Err(None) => return Ok(Status::Unavailable),
            Err(Some(_)) => {}
        }
    }
}

/// A missing/cleared action is different from a compositor-registered action with an empty
/// display name (XDPH). Ignore notifications about any other application's session.
fn changed_status(
    message: &zbus::Message,
    path: &OwnedObjectPath,
) -> Result<Option<Status>, Error> {
    type WireShortcut<'a> = (&'a str, HashMap<&'a str, Value<'a>>);
    let body = message.body();
    let (changed, shortcuts): (zvariant::ObjectPath<'_>, Vec<WireShortcut<'_>>) =
        body.deserialize()?;
    if changed.as_str() != path.as_str() {
        return Ok(None);
    }
    let trigger = shortcuts
        .iter()
        .find(|(id, _)| *id == OPEN)
        .and_then(|(_, fields)| fields.get("trigger_description"));
    Ok(Some(match trigger {
        Some(value) => Status::Active(value.downcast_ref::<&str>()?.to_owned()),
        None => Status::Refused,
    }))
}

fn trigger(shortcuts: &[Shortcut]) -> Option<&str> {
    shortcuts
        .iter()
        .find(|shortcut| shortcut.id() == OPEN)
        .map(Shortcut::trigger_description)
}

fn is_our_activation(path: &OwnedObjectPath, signal: &Activated) -> bool {
    signal.shortcut_id() == OPEN && signal.session_handle().as_str() == path.as_str()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn revocation_without_trigger_is_not_dropped() -> Result<(), Box<dyn std::error::Error>> {
        let current = OwnedObjectPath::try_from("/session/current")?;
        let other = OwnedObjectPath::try_from("/session/old")?;
        let fields = HashMap::from([("description", Value::from("Open Arke"))]);
        let signal = zbus::Message::signal(
            OBJECT,
            "org.freedesktop.portal.GlobalShortcuts",
            "ShortcutsChanged",
        )?
        .build(&(&current, vec![(OPEN, fields)]))?;
        assert_eq!(changed_status(&signal, &other)?, None);
        assert_eq!(changed_status(&signal, &current)?, Some(Status::Refused));
        Ok(())
    }

    #[test]
    fn foreign_activations_are_ignored() -> Result<(), Box<dyn std::error::Error>> {
        let current = OwnedObjectPath::try_from("/session/current")?;
        for (path, action, expected) in [
            ("/session/old", "open", false),
            ("/session/current", "another", false),
            ("/session/current", "open", true),
        ] {
            let signal = serde_json::from_value(serde_json::json!([path, action, 0, {}]))?;
            assert_eq!(is_our_activation(&current, &signal), expected);
        }
        Ok(())
    }

    #[test]
    fn restored_grant_without_a_trigger_name() -> Result<(), zvariant::Error> {
        fn listed(id: &str, trigger: &str) -> Result<Shortcut, zvariant::Error> {
            let fields = HashMap::from([
                ("description", Value::from("Open Arke")),
                ("trigger_description", Value::from(trigger)),
            ]);
            let context = zvariant::serialized::Context::new_dbus(zvariant::LE, 0);
            Ok(zvariant::to_bytes(context, &(id, fields))?.deserialize()?.0)
        }
        let mut shortcuts = vec![listed("other", "Super+E")?];
        assert_eq!(trigger(&shortcuts), None);
        shortcuts.push(listed("open", "")?);
        assert_eq!(trigger(&shortcuts), Some(""));
        shortcuts[1] = listed("open", "Ctrl+F8")?;
        assert_eq!(trigger(&shortcuts), Some("Ctrl+F8"));
        Ok(())
    }

    #[test]
    fn cancelled_permission_is_not_a_missing_backend() {
        assert_eq!(
            error_status(&ResponseError::Cancelled.into()),
            Status::Refused
        );
        assert_eq!(
            error_status(&PortalError::NotAllowed("denied".into()).into()),
            Status::Refused
        );
        assert_eq!(error_status(&Error::NoResponse), Status::Unavailable);
        assert_eq!(
            error_status(&ResponseError::Other.into()),
            Status::Unavailable
        );
    }
}
