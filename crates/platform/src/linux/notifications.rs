//! Desktop notifications through `org.freedesktop.Notifications` on the session bus.
//!
//! The caller supplies already localized text and decides which thread waits for the reply. A
//! desktop without a notification service simply returns the D-Bus error; notifications never
//! carry a file operation's result.

use std::collections::HashMap;

/// Shows one transient notification. `summary` is its heading and `body` its detail. The
/// returned id can replace the notification later; Arke's file-operation notices do not need to.
pub fn notify(summary: &str, body: &str) -> Result<u32, zbus::Error> {
    let connection = zbus::blocking::Connection::session()?;
    let proxy = zbus::blocking::Proxy::new(
        &connection,
        "org.freedesktop.Notifications",
        "/org/freedesktop/Notifications",
        "org.freedesktop.Notifications",
    )?;
    // An empty map still needs the D-Bus signature a{sv}; naming the value type supplies it.
    let hints: HashMap<String, zbus::zvariant::Value<'_>> = HashMap::new();
    proxy.call(
        "Notify",
        &(
            "Arke",
            0_u32,
            "arke",
            summary,
            body,
            Vec::<String>::new(),
            hints,
            -1_i32,
        ),
    )
}
