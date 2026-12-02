//! The instance protocol over the session bus: the first Arke owns the D-Bus name
//! `org.arke.Arke` and answers the others ([`crate::instance`]'s `Request`s, as the bytes the
//! Windows pipe carries), so a later `arke <folder>` opens in the running Arke instead of
//! another process, and `--api` asks it. Only an explicit resident/background launch takes the
//! name; without a host for its icon it gives up residency when its last window closes.
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::instance::{Asked, Quit, Reply, Request, SendOutcome};
use crate::shell::ShellError;

/// The D-Bus name of the running Arke, and its object.
const BUS_NAME: &str = "org.arke.Arke";
const OBJECT: &str = "/org/arke/Arke";

/// The first instance: holding it means this process answers the others. The connection serves
/// on its own thread for as long as this lives (the process's life).
pub(crate) struct Listener {
    _connection: zbus::blocking::Connection,
    ready: flume::Sender<Handler>,
}

type Handler = Box<dyn Fn(Request) -> Reply + Send + Sync>;

/// Whether an Arke owns the name.
pub(crate) fn resident_exists() -> bool {
    bus()
        .and_then(|connection| {
            let proxy = zbus::blocking::Proxy::new(
                &connection,
                "org.freedesktop.DBus",
                "/org/freedesktop/DBus",
                "org.freedesktop.DBus",
            )
            .ok()?;
            let owned: bool = proxy.call("NameHasOwner", &(BUS_NAME,)).ok()?;
            Some(owned)
        })
        .unwrap_or(false)
}

fn bus() -> Option<zbus::blocking::Connection> {
    zbus::blocking::Connection::session().ok()
}

/// The D-Bus object the others call.
struct Arke {
    ready: flume::Receiver<Handler>,
    handler: Option<Handler>,
}

#[zbus::interface(name = "org.arke.Arke")]
impl Arke {
    /// A request as the pipe carries it; the reply as the pipe writes it.
    async fn request(&mut self, data: Vec<u8>) -> Vec<u8> {
        // The bus name is claimed before GPUI starts. A launch during that interval must wait
        // for the real handler, not get a spurious failure and open a second process/window.
        if self.handler.is_none() {
            self.handler = self.ready.recv_async().await.ok();
        }
        let reply = match (&self.handler, crate::instance::decode(&data)) {
            (Some(handler), Some(request)) => handler(request),
            _ => Reply::Status(false),
        };
        match reply {
            Reply::Status(status) => vec![u8::from(status)],
            Reply::Data(data) => data,
        }
    }
}

/// Takes the name: `None` when another Arke has it, or there is no session bus.
pub(crate) fn listen() -> Option<Listener> {
    let (ready, receiver) = flume::bounded(1);
    let built = zbus::blocking::connection::Builder::session()
        .and_then(|builder| {
            builder
                .allow_name_replacements(false)
                .replace_existing_names(false)
                .name(BUS_NAME)
        })
        .and_then(|builder| {
            builder.serve_at(
                OBJECT,
                Arke {
                    ready: receiver,
                    handler: None,
                },
            )
        })
        .and_then(zbus::blocking::connection::Builder::build);
    match built {
        Ok(connection) => Some(Listener {
            _connection: connection,
            ready,
        }),
        Err(error) => {
            log::info!("session bus: {error}");
            None
        }
    }
}

/// Answers requests with `handler` (on the bus's thread) until the process ends.
pub(crate) fn serve<R: Into<Reply>>(
    listener: Listener,
    handler: impl Fn(Request) -> R + Send + Sync + 'static,
) {
    // The name is this connection's: it lives as long as the process.
    static KEEP: parking_lot::Mutex<Option<Listener>> = parking_lot::Mutex::new(None);
    let _ = listener
        .ready
        .send(Box::new(move |request| handler(request).into()));
    KEEP.lock().replace(listener);
}

/// Hands `request` to the Arke that owns the name; the exchange runs on a helper thread and the
/// caller waits at most `timeout`.
pub(crate) fn send(request: &Request, timeout: Duration) -> SendOutcome {
    match exchange(crate::instance::encode(request), timeout) {
        Asked::Replied(reply) if reply == [1] => SendOutcome::Delivered,
        Asked::NoServer => SendOutcome::NoServer,
        Asked::Failed | Asked::Replied(_) => SendOutcome::Failed,
    }
}

/// [`send`] for the integration API: the reply's bytes.
pub(crate) fn ask(json: &str, timeout: Duration) -> Asked {
    exchange(
        crate::instance::encode(&Request::Api(json.to_owned())),
        timeout,
    )
}

/// Asks the Arke that owns the name to quit.
pub(crate) fn quit_resident_of(_exe: &Path, timeout: Duration) -> Quit {
    match send(&Request::Quit, timeout) {
        SendOutcome::Delivered | SendOutcome::NoServer => Quit::Gone,
        SendOutcome::Failed => Quit::StillRunning,
    }
}

/// A single round trip, including looking up the owner. The client deadline also covers bus
/// connection setup; a wedged session bus must not stall an ordinary foreground launch.
fn exchange(data: Vec<u8>, timeout: Duration) -> Asked {
    let (tx, rx) = flume::bounded(1);
    let spawned = std::thread::Builder::new()
        .name("arke-instance-client".into())
        .spawn(move || {
            let _ = tx.send(call(&data, timeout));
        });
    if spawned.is_err() {
        return Asked::Failed;
    }
    rx.recv_timeout(timeout).unwrap_or(Asked::Failed)
}

fn call(data: &[u8], timeout: Duration) -> Asked {
    let Ok(connection) = zbus::blocking::connection::Builder::session()
        .and_then(|b| b.method_timeout(timeout).build())
    else {
        return Asked::NoServer;
    };
    match connection.call_method(Some(BUS_NAME), OBJECT, Some(BUS_NAME), "Request", &(data,)) {
        Ok(reply) => reply
            .body()
            .deserialize()
            .map_or(Asked::Failed, Asked::Replied),
        Err(zbus::Error::MethodError(name, _, _))
            if matches!(
                name.as_str(),
                "org.freedesktop.DBus.Error.ServiceUnknown"
                    | "org.freedesktop.DBus.Error.NameHasNoOwner"
            ) =>
        {
            Asked::NoServer
        }
        Err(_) => Asked::Failed,
    }
}

/// Path field in the shared UTF-16 instance protocol. Escape non-UTF-8 bytes with the same
/// reversible encoding as the file list, including literal replacement characters.
pub(crate) fn os_str_to_wide(s: &std::ffi::OsStr) -> Vec<u16> {
    if let Some(text) = s
        .to_str()
        .filter(|s| !s.contains(char::REPLACEMENT_CHARACTER))
    {
        return text.encode_utf16().collect();
    }
    arke_core::name::encode(s).encode_utf16().collect()
}

/// The string `units` ([`os_str_to_wide`]) stand for.
pub(crate) fn os_string_from_wide(units: &[u16]) -> std::ffi::OsString {
    let text = String::from_utf16_lossy(units);
    match arke_core::name::decode(&text) {
        std::borrow::Cow::Borrowed(_) => text.into(),
        std::borrow::Cow::Owned(raw) => raw,
    }
}

/// The command line as the system passed it, as text: Linux hands each argument on its own, so
/// they are joined as a shell would quote them.
pub(crate) fn raw_command_line() -> String {
    std::env::args_os()
        .skip(1)
        .map(|arg| quote(&arg))
        .collect::<Vec<_>>()
        .join(" ")
}

/// `arg` quoted for a POSIX shell's command line: in single quotes, with each `'` of the
/// argument ended, escaped and started again.
fn quote(arg: &std::ffi::OsStr) -> String {
    let text = arg.to_string_lossy();
    if !text.is_empty()
        && !text.chars().any(|c| {
            c.is_whitespace()
                || matches!(
                    c,
                    '\'' | '"'
                        | '\\'
                        | '$'
                        | '`'
                        | '|'
                        | '&'
                        | ';'
                        | '('
                        | ')'
                        | '<'
                        | '>'
                        | '*'
                        | '?'
                        | '#'
                        | '~'
                        | '='
                        | '%'
                )
        })
    {
        return text.into_owned();
    }
    format!("'{}'", text.replace('\'', r"'\''"))
}

/// Files a drop or the clipboard stands for that aren't on disk yet: Windows' virtual files
/// (an Outlook attachment, files in a zip folder). Linux's drops and clipboards carry files
/// that are on disk, so there are none: the type is never made here, and its methods are the
/// ones the shared code calls on a value it never has.
pub(crate) enum VirtualDrop {}

impl VirtualDrop {
    /// The first top-level name and how many top-level items there are.
    pub(crate) fn subject(&self) -> Option<(String, usize)> {
        match *self {}
    }

    /// Writes the items into `stage`.
    pub(crate) fn extract(
        self,
        stage: &Path,
        progress: &arke_platform::types::OpProgress,
    ) -> arke_platform::types::Extraction {
        let _ = (stage, progress);
        match self {}
    }
}

/// Whether dropped paths stand for virtual files: never on Linux.
pub(crate) fn is_virtual_drop(_paths: &[PathBuf]) -> bool {
    false
}

/// Xdnd and Wayland deliver file URIs, never a marshaled Windows shell drop target.
pub(crate) fn is_shell_drop(_paths: &[PathBuf]) -> bool {
    false
}

/// The virtual files of the drop being handled: there are none.
pub(crate) fn take_virtual_drop() -> Option<Result<VirtualDrop, ShellError>> {
    None
}

/// What the tests' fake clipboard holds for a drop of virtual files: on Windows the platform's
/// own data object; nothing here, as there are no virtual files.
#[cfg(test)]
#[derive(Clone, Debug)]
pub(crate) struct DropData;

#[cfg(test)]
impl VirtualDrop {
    /// Reads the drop the tests' fake clipboard holds: there is none to read on Linux.
    pub(crate) fn take(_data: &DropData) -> Result<Self, arke_platform::error::PlatformError> {
        Err(arke_platform::error::PlatformError::VirtualNone)
    }
}

/// What [`clipboard_thread`] and [`drop_thread`] give back on Windows: a thread set up for
/// COM. Nothing is needed here.
pub(crate) struct ThreadSetup;

/// Sets this thread up for the clipboard's data: nothing to do on Linux.
pub(crate) fn clipboard_thread() -> ThreadSetup {
    ThreadSetup
}

/// Sets this thread up to read a drop's files and write them out: nothing to do on Linux.
pub(crate) fn drop_thread() -> ThreadSetup {
    ThreadSetup
}

/// Runs `f` as it is, and waits for it: the thread it runs on needs no apartment. The `Result`
/// is the Windows signature's (a thread that can't start fails there).
#[expect(
    clippy::unnecessary_wraps,
    reason = "the Windows one fails when its thread can't start"
)]
pub(crate) fn run_on_file_op_thread<T: Send>(f: impl FnOnce() -> T + Send) -> std::io::Result<T> {
    Ok(f())
}

/// Run just this test in a subprocess with a fresh bus, never using the developer's bus or
/// changing the multithreaded parent test binary's environment. `true` in that child alone.
#[cfg(test)]
pub(super) fn private_session(module: &str, test: &str) -> bool {
    use std::os::unix::fs::PermissionsExt as _;

    const MARKER: &str = "ARKE_PRIVATE_SESSION_TEST";
    let (_, module) = module.split_once("::").unwrap();
    let name = format!("{module}::{test}");
    if std::env::var(MARKER).ok().as_deref() == Some(name.as_str()) {
        return true;
    }
    let profile = tempfile::Builder::new()
        .permissions(std::fs::Permissions::from_mode(0o700))
        .tempdir()
        .unwrap();
    let output = std::process::Command::new("dbus-run-session")
        .arg("--")
        .arg(std::env::current_exe().unwrap())
        .args(["--exact", &name, "--nocapture"])
        .env(MARKER, &name)
        .env("HOME", profile.path())
        .env("XDG_CONFIG_HOME", profile.path())
        .env("XDG_CONFIG_DIRS", profile.path())
        .env("XDG_DATA_HOME", profile.path())
        .env("XDG_DATA_DIRS", profile.path())
        .env("XDG_CACHE_HOME", profile.path())
        .env("XDG_STATE_HOME", profile.path())
        .env("XDG_RUNTIME_DIR", profile.path())
        .env_remove("DISPLAY")
        .env_remove("WAYLAND_DISPLAY")
        .output()
        .expect("dbus-run-session for isolated Linux desktop tests");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success() && stdout.contains("1 passed"),
        "{stdout}\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::ffi::OsStrExt as _;

    #[test]
    fn plain_launch_uses_but_never_creates_the_resident() {
        if !private_session(
            module_path!(),
            "plain_launch_uses_but_never_creates_the_resident",
        ) {
            return;
        }
        let request = Request::Search("a folder".into());
        assert!(matches!(
            crate::hand_off(&request, false),
            crate::HandOff::Standalone
        ));
        assert!(!resident_exists());
        let crate::HandOff::BecomeResident(listener) = crate::hand_off(&request, true) else {
            panic!("explicit resident did not acquire the free name");
        };
        assert!(
            listen().is_none(),
            "a second --background must not replace the owner"
        );
        let (tx, rx) = flume::bounded(1);
        serve(listener, move |request| {
            tx.send(request).unwrap();
            true
        });
        assert!(matches!(
            crate::hand_off(&request, false),
            crate::HandOff::Done
        ));
        assert_eq!(rx.recv().unwrap(), request);
    }

    #[test]
    fn strings_round_trip_as_far_as_unicode_goes() {
        let units = os_str_to_wide(std::ffi::OsStr::new("报告\\a"));
        assert_eq!(units, "报告\\a".encode_utf16().collect::<Vec<_>>());
        assert_eq!(
            os_string_from_wide(&units),
            std::ffi::OsString::from("报告\\a")
        );
        // Bytes that are no Unicode are replaced, as text has to be for the protocols.
        let raw = std::ffi::OsStr::from_bytes(&[b'a', 0xFF, b'b']);
        assert_eq!(
            os_string_from_wide(&os_str_to_wide(raw)).to_string_lossy(),
            "a\u{FFFD}b"
        );
    }

    #[test]
    fn arguments_are_quoted_for_a_shell() {
        assert_eq!(quote(std::ffi::OsStr::new("plain")), "plain");
        assert_eq!(quote(std::ffi::OsStr::new("two words")), "'two words'");
        assert_eq!(quote(std::ffi::OsStr::new("it's")), r"'it'\''s'");
        assert_eq!(quote(std::ffi::OsStr::new("")), "''");
        assert_eq!(quote(std::ffi::OsStr::new("$HOME")), "'$HOME'");
    }

    #[test]
    fn nothing_is_virtual_and_threads_need_nothing() {
        assert!(!is_virtual_drop(&[PathBuf::from("/x")]));
        assert!(take_virtual_drop().is_none());
        let _setup = clipboard_thread();
        let _setup = drop_thread();
        assert_eq!(run_on_file_op_thread(|| 7).unwrap(), 7);
    }
}
