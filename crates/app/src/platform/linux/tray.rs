//! A StatusNotifierItem and its com.canonical.dbusmenu. ksni exports both objects; only the
//! worker touches its blocking handle. A watcher can exist with no host: residency requires
//! both successful item registration and `IsStatusNotifierHostRegistered`.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use flume::{Receiver, Sender};
use ksni::blocking::{Handle, TrayMethods as _};
use ksni::menu::{CheckmarkItem, StandardItem};
use rust_i18n::t;
use zbus::blocking::{Connection, MessageIterator};

use crate::platform::tray::TrayCommand;

const WATCHER: &str = "org.kde.StatusNotifierWatcher";
const PATH: &str = "/StatusNotifierWatcher";
const HOST: &str = "IsStatusNotifierHostRegistered";

static HOSTED: AtomicBool = AtomicBool::new(false);
static CONTROL: OnceLock<Control> = OnceLock::new();

struct Control {
    changes: Sender<Change>,
    host_changes: Receiver<()>,
}

enum Change {
    Visible(bool),
    Takeover(bool),
    Update(Option<String>),
    Language,
    Host,
    Watcher { present: bool },
    Stop,
}

pub(crate) fn install() -> Option<Receiver<TrayCommand>> {
    let (commands, rx) = flume::unbounded();
    let (changes, requests) = flume::unbounded();
    let (notify, host_changes) = flume::bounded(1);
    let signals = changes.clone();
    std::thread::Builder::new()
        .name("arke-tray".into())
        .spawn(move || {
            if let Err(error) = run(commands, requests, signals, &notify) {
                log::warn!("notification area unavailable: {error}");
            }
            publish(false, &notify);
        })
        .ok()?;
    CONTROL
        .set(Control {
            changes,
            host_changes,
        })
        .ok()?;
    Some(rx)
}

pub(crate) fn host_changes() -> Option<Receiver<()>> {
    CONTROL.get().map(|c| c.host_changes.clone())
}

pub(crate) fn hosted() -> bool {
    HOSTED.load(Ordering::Acquire)
}

fn publish(hosted: bool, notify: &Sender<()>) {
    if HOSTED.swap(hosted, Ordering::AcqRel) != hosted {
        // A wakeup, not a history: the UI always checks the latest state.
        let _ = notify.try_send(());
    }
}

fn change(request: Change) -> bool {
    CONTROL
        .get()
        .is_some_and(|c| c.changes.send(request).is_ok())
}

pub(crate) fn set_visible(on: bool) -> bool {
    change(Change::Visible(on))
}

pub(crate) fn remove() {
    change(Change::Stop);
}

pub(crate) fn set_takeover(on: bool) {
    change(Change::Takeover(on));
}

pub(crate) fn set_update(version: Option<String>) {
    change(Change::Update(version));
}

pub(crate) fn language_changed() {
    change(Change::Language);
}

fn run(
    commands: Sender<TrayCommand>,
    requests: Receiver<Change>,
    signals: Sender<Change>,
    notify: &Sender<()>,
) -> zbus::Result<()> {
    let bus = zbus::blocking::connection::Builder::session()?
        .method_timeout(Duration::from_secs(2))
        .build()?;
    watch(&bus, signals)?;
    let mut item = Item {
        commands,
        takeover: false,
        update: None,
    };
    let mut handle: Option<Handle<Item>> = None;
    let mut visible = false;
    while let Ok(request) = requests.recv() {
        match request {
            Change::Visible(on) => visible = on,
            Change::Host => (),
            Change::Watcher { present } => {
                if !present {
                    // A new owner can already be on the bus. Its own signal will register us.
                    publish(false, notify);
                    stop(&mut handle);
                    continue;
                }
                stop(&mut handle);
            }
            Change::Stop => break,
            change => {
                match change {
                    Change::Takeover(on) if item.takeover != on => item.takeover = on,
                    Change::Update(version) if item.update != version => item.update = version,
                    Change::Language => (),
                    _ => continue,
                }
                if let Some(handle) = &handle {
                    let _ = handle.update(|current| {
                        current.takeover = item.takeover;
                        current.update.clone_from(&item.update);
                    });
                }
                continue;
            }
        }
        if !visible || !has_host(&bus) {
            publish(false, notify);
            stop(&mut handle);
        } else if handle.is_none() {
            match item.clone().spawn() {
                Ok(new) => handle = Some(new),
                Err(error) => log::info!("cannot register notification area icon: {error}"),
            }
            publish(handle.is_some(), notify);
        }
    }
    publish(false, notify);
    stop(&mut handle);
    bus.close()
}

fn stop(handle: &mut Option<Handle<Item>>) {
    if let Some(handle) = handle.take() {
        handle.shutdown().wait();
    }
}

fn has_host(bus: &Connection) -> bool {
    bus.call_method(
        Some(WATCHER),
        PATH,
        Some("org.freedesktop.DBus.Properties"),
        "Get",
        &(WATCHER, HOST),
    )
    .and_then(|reply| reply.body().deserialize::<zbus::zvariant::OwnedValue>())
    .is_ok_and(|value| matches!(bool::try_from(value), Ok(true)))
}

/// Install matches *before* the first probe so a host starting during registration isn't lost.
/// Both KDE's explicit host signals and PropertiesChanged are used by desktop panels.
fn watch(bus: &Connection, changes: Sender<Change>) -> zbus::Result<()> {
    let messages = MessageIterator::from(bus);
    let daemon = zbus::blocking::fdo::DBusProxy::new(bus)?;
    for rule in [
        format!(
            "type='signal',sender='org.freedesktop.DBus',interface='org.freedesktop.DBus',member='NameOwnerChanged',arg0='{WATCHER}'"
        ),
        format!(
            "type='signal',sender='{WATCHER}',path='{PATH}',interface='{WATCHER}',member='StatusNotifierHostRegistered'"
        ),
        format!(
            "type='signal',sender='{WATCHER}',path='{PATH}',interface='{WATCHER}',member='StatusNotifierHostUnregistered'"
        ),
        format!(
            "type='signal',sender='{WATCHER}',path='{PATH}',interface='org.freedesktop.DBus.Properties',member='PropertiesChanged',arg0='{WATCHER}'"
        ),
    ] {
        daemon.add_match_rule(zbus::MatchRule::try_from(rule.as_str())?)?;
    }
    std::thread::Builder::new()
        .name("arke-tray-host".into())
        .spawn(move || {
            for reply in messages {
                let Ok(message) = reply else { break };
                if message.message_type() != zbus::message::Type::Signal {
                    continue;
                }
                let header = message.header();
                let change = match header.member().map(zbus::names::MemberName::as_str) {
                    Some("NameOwnerChanged") => {
                        let body = message.body();
                        let Ok((WATCHER, _, owner)) = body.deserialize::<(&str, &str, &str)>()
                        else {
                            continue;
                        };
                        Change::Watcher {
                            present: !owner.is_empty(),
                        }
                    }
                    Some(
                        "StatusNotifierHostRegistered"
                        | "StatusNotifierHostUnregistered"
                        | "PropertiesChanged",
                    ) => Change::Host,
                    _ => continue,
                };
                if changes.send(change).is_err() {
                    break;
                }
            }
            let _ = changes.send(Change::Stop);
        })?;
    Ok(())
}

#[derive(Clone)]
struct Item {
    commands: Sender<TrayCommand>,
    takeover: bool,
    update: Option<String>,
}

impl Item {
    fn send(&self, command: TrayCommand) {
        let _ = self.commands.send(command);
    }

    fn action(label: String, command: TrayCommand) -> ksni::MenuItem<Self> {
        StandardItem {
            label,
            activate: Box::new(move |item: &mut Self| item.send(command)),
            ..Default::default()
        }
        .into()
    }
}

impl ksni::Tray for Item {
    fn id(&self) -> String {
        "arke".into()
    }
    fn title(&self) -> String {
        "Arke".into()
    }

    fn activate(&mut self, _x: i32, _y: i32) {
        self.send(TrayCommand::Open);
    }

    fn icon_pixmap(&self) -> Vec<ksni::Icon> {
        // IconPixmap alone also works when this portable binary never installed hicolor icons.
        static ICON: std::sync::LazyLock<Vec<ksni::Icon>> = std::sync::LazyLock::new(|| {
            let bytes = include_bytes!("../../../assets/brand/arke-32.png");
            let Ok(image) = image::load_from_memory_with_format(bytes, image::ImageFormat::Png)
            else {
                return Vec::new();
            };
            let rgba = image.into_rgba8();
            let (width, height) = rgba.dimensions();
            let mut data = rgba.into_raw();
            for pixel in data.as_chunks_mut::<4>().0 {
                pixel.rotate_right(1);
            }
            vec![ksni::Icon {
                width: width.cast_signed(),
                height: height.cast_signed(),
                data,
            }]
        });
        ICON.clone()
    }

    fn menu(&self) -> Vec<ksni::MenuItem<Self>> {
        let mut menu = vec![
            Self::action(t!("tray.open").into_owned(), TrayCommand::Open),
            CheckmarkItem {
                label: t!("tray.takeover").into_owned(),
                checked: self.takeover,
                activate: Box::new(|item: &mut Self| item.send(TrayCommand::ToggleTakeover)),
                ..Default::default()
            }
            .into(),
        ];
        if let Some(version) = &self.update {
            menu.push(Self::action(
                t!("tray.update", version = version).into_owned(),
                TrayCommand::Update,
            ));
        }
        menu.push(ksni::MenuItem::Separator);
        menu.push(Self::action(
            t!("tray.quit").into_owned(),
            TrayCommand::Quit,
        ));
        menu
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;
    use std::sync::Arc;
    use zbus::blocking::Proxy;
    use zbus::zvariant::{OwnedObjectPath, OwnedValue, Value};

    const DEADLINE: Duration = Duration::from_secs(4);
    struct Watcher {
        host: Arc<AtomicBool>,
        registrations: Sender<String>,
        probed: Sender<()>,
    }

    #[zbus::interface(name = "org.kde.StatusNotifierWatcher")]
    impl Watcher {
        fn register_status_notifier_item(&self, service: String) {
            self.registrations.send(service).unwrap();
        }

        #[zbus(property)]
        fn is_status_notifier_host_registered(&self) -> bool {
            let present = self.host.load(Ordering::Acquire);
            let _ = self.probed.try_send(());
            present
        }
    }

    #[test]
    fn the_panel_can_open_quit_and_recover_after_host_or_watcher_loss() {
        if !super::super::pipe::private_session(
            module_path!(),
            "the_panel_can_open_quit_and_recover_after_host_or_watcher_loss",
        ) {
            return;
        }
        let host = Arc::new(AtomicBool::new(false));
        let (registrations, registered) = flume::unbounded();
        let (probed, first_probe) = flume::bounded(1);
        let bus = zbus::blocking::connection::Builder::session()
            .unwrap()
            .name(WATCHER)
            .unwrap()
            .serve_at(
                PATH,
                Watcher {
                    host: Arc::clone(&host),
                    registrations,
                    probed,
                },
            )
            .unwrap()
            .method_timeout(DEADLINE)
            .build()
            .unwrap();
        let commands = install().unwrap();
        let changes = host_changes().unwrap();
        set_takeover(true);
        set_update(Some("2.0".into()));
        assert!(set_visible(true));
        first_probe.recv_timeout(DEADLINE).unwrap();
        assert!(!hosted(), "owning the watcher name does not make a panel");
        let host_signal = |on| {
            host.store(on, Ordering::Release);
            let signal = if on {
                "StatusNotifierHostRegistered"
            } else {
                "StatusNotifierHostUnregistered"
            };
            bus.emit_signal(None::<&str>, PATH, WATCHER, signal, &())
                .unwrap();
        };
        host_signal(true);
        changes.recv_timeout(DEADLINE).unwrap();
        assert!(hosted());
        let service = registered.recv_timeout(DEADLINE).unwrap();
        exercise_menu(&bus, &service, &commands);

        host_signal(false);
        changes.recv_timeout(DEADLINE).unwrap();
        assert!(!hosted());
        host_signal(true);
        changes.recv_timeout(DEADLINE).unwrap();
        assert!(hosted());
        bus.release_name(WATCHER).unwrap();
        changes.recv_timeout(DEADLINE).unwrap();
        assert!(!hosted());
        bus.request_name(WATCHER).unwrap();
        changes.recv_timeout(DEADLINE).unwrap();
        assert!(hosted());
        assert!(set_visible(false));
        changes.recv_timeout(DEADLINE).unwrap();
        assert!(!hosted());
        remove();
    }

    fn exercise_menu(bus: &Connection, service: &str, commands: &Receiver<TrayCommand>) {
        type Node = (i32, HashMap<String, OwnedValue>, Vec<OwnedValue>);
        let sni = Proxy::new(
            bus,
            service,
            "/StatusNotifierItem",
            "org.kde.StatusNotifierItem",
        )
        .unwrap();
        sni.call::<_, _, ()>("Activate", &(0i32, 0i32)).unwrap();
        assert_eq!(commands.recv_timeout(DEADLINE).unwrap(), TrayCommand::Open);
        let pixmaps: Vec<(i32, i32, Vec<u8>)> = sni.get_property("IconPixmap").unwrap();
        assert!(
            pixmaps
                .iter()
                .any(|(w, h, data)| *w > 0 && *h > 0 && data.len() == (w * h * 4) as usize)
        );
        let path: OwnedObjectPath = sni.get_property("Menu").unwrap();
        let menu = Proxy::new(bus, service, path.as_str(), "com.canonical.dbusmenu").unwrap();
        let (_, (_, _, children)): (u32, Node) = menu
            .call("GetLayout", &(0i32, -1i32, Vec::<String>::new()))
            .unwrap();
        let items: HashMap<_, _> = children
            .into_iter()
            .filter_map(|node| {
                let (id, mut props, _): Node = node.try_into().unwrap();
                let label = String::try_from(props.remove("label")?).unwrap();
                Some((label, (id, props)))
            })
            .collect();
        for (label, command) in [
            (t!("tray.open"), TrayCommand::Open),
            (t!("tray.quit"), TrayCommand::Quit),
            (t!("tray.takeover"), TrayCommand::ToggleTakeover),
            (t!("tray.update", version = "2.0"), TrayCommand::Update),
        ] {
            let (id, props) = &items[label.as_ref()];
            if command == TrayCommand::ToggleTakeover {
                assert_eq!(i32::try_from(&props["toggle-state"]).unwrap(), 1);
            }
            menu.call::<_, _, ()>("Event", &(*id, "clicked", Value::I32(0), 0u32))
                .unwrap();
            assert_eq!(commands.recv_timeout(DEADLINE).unwrap(), command);
        }
    }
}
