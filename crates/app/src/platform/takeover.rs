//! "Open folders in Arke": Arke stands in for the system's file manager, so folders other
//! programs open (and their "Show in folder") show in Arke.
//!
//! What shared code needs of it: [`OpenRequest`], a folder the system's file manager would have
//! shown, and the entry points main.rs starts, follows the setting with and stops. On Windows
//! (`platform/windows/`) these are the folder handler registration (`folder_handler.rs`), the COM
//! class the folder verbs call (`folder_com.rs`), a watcher that takes over File Explorer's new
//! windows (`takeover.rs`), a Win+E hook (`e_hook.rs`) and a stand-in shell window that collects
//! what a "Show in folder" caller selects (`openinfolder.rs`).

pub(crate) use arke_platform::takeover::OpenRequest;

// The watcher for the system file manager's new windows; requests arrive on its channel.
#[cfg(windows)]
pub(crate) use super::windows::takeover::Watcher;

// The system's "open the file manager" key, where it skips the registration (Windows: Win+E
// with File Explorer's direct launch): a hook that takes it, and whether it is needed.
#[cfg(windows)]
pub(crate) use super::windows::e_hook::{
    Hook as KeyHook, direct_launch_active as key_skips_handler,
};

// The system calling the resident Arke to open folders (Windows: the folder verbs' COM class):
// answering while resident, passing calls on when started for them while another Arke is
// resident, and the argument the system starts Arke with for that.
#[cfg(windows)]
pub(crate) use super::windows::folder_com::{
    forward_until_idle, is_embedding_arg as is_server_start_arg, serve,
};

// "Show in folder" while Arke is the folder handler: what the caller selects, collected for the
// running Arke.
#[cfg(windows)]
pub(crate) use super::windows::openinfolder::{
    Linger as ShowInFolder, start as catch_show_in_folder,
};

// The registration that makes Arke the file manager: whether this process may touch it, keeping
// it in step with the setting, `--restore-explorer`, and what it is now (for a bug report).
#[cfg(windows)]
pub(crate) use super::windows::folder_handler::{
    describe as describe_registration, follow_registration, restore_cli,
    shell_allowed as registration_allowed,
};

// Linux: none of it yet. No desktop has one registration that would make a program its file
// manager (each has its own way), and Arke isn't the desktop's. The settings that drive it are
// Windows' alone; should one be on all the same (a settings file copied from Windows), the
// watcher and the hook answer that they can't start, and nothing happens.

/// The watcher, which never starts here ([`Watcher::start`]).
#[cfg(target_os = "linux")]
pub(crate) enum Watcher {}

#[cfg(target_os = "linux")]
impl Watcher {
    /// Never starts: `None`.
    pub(crate) fn start(_tx: flume::Sender<OpenRequest>) -> Option<Self> {
        None
    }
}

/// The key hook, which never installs here ([`KeyHook::start`]).
#[cfg(target_os = "linux")]
pub(crate) enum KeyHook {}

#[cfg(target_os = "linux")]
impl KeyHook {
    /// Never installs: `None`.
    pub(crate) fn start(_tx: flume::Sender<()>) -> Option<Self> {
        None
    }
}

/// Whether Windows sends Win+E straight to File Explorer (there is nothing to hook on Linux).
#[cfg(target_os = "linux")]
pub(crate) fn key_skips_handler() -> bool {
    false
}

/// Nothing calls the resident Arke for its folders on Linux: nothing to serve, so a channel
/// nothing sends on.
#[cfg(target_os = "linux")]
pub(crate) fn serve() -> flume::Receiver<bool> {
    flume::unbounded().1
}

#[cfg(target_os = "linux")]
pub(crate) fn forward_until_idle() {}

#[cfg(target_os = "linux")]
pub(crate) fn is_server_start_arg(_arg: &str) -> bool {
    false
}

/// The stand-in shell window of "Show in folder", which never opens here.
#[cfg(target_os = "linux")]
pub(crate) struct ShowInFolder;

#[cfg(target_os = "linux")]
impl ShowInFolder {
    /// Nothing to wait for.
    pub(crate) fn wait(self) {
        let _ = self;
    }
}

/// Whether this process may touch the registration: it is the user's own files.
#[cfg(target_os = "linux")]
pub(crate) fn registration_allowed() -> bool {
    crate::platform::linux::default_manager::registration_allowed()
}

/// "Show in folder" while Arke is the file manager: it isn't, so no window stands in.
#[cfg(target_os = "linux")]
pub(crate) fn catch_show_in_folder(
    _folder: std::path::PathBuf,
    _deliver: impl FnOnce(std::path::PathBuf, Vec<std::path::PathBuf>) + Send + 'static,
) -> Option<ShowInFolder> {
    None
}

/// Keeps `arke.desktop` the default for folders in step with the setting
/// (`platform/linux/default_manager.rs`).
#[cfg(target_os = "linux")]
pub(crate) fn follow_registration(
    store: &gpui::Entity<crate::settings::SettingsStore>,
    resident: bool,
    cx: &mut gpui::App,
) {
    crate::platform::linux::default_manager::follow_registration(store, resident, cx);
}

/// What the registration is now, for a bug report: the defaults and the entry.
#[cfg(target_os = "linux")]
pub(crate) fn describe_registration() -> Vec<String> {
    crate::platform::linux::default_manager::describe_registration()
}

/// `--restore-explorer`: undoes the registration (the default for folders is Arke's no longer).
#[cfg(target_os = "linux")]
pub(crate) fn restore_cli() -> bool {
    crate::platform::linux::default_manager::restore_cli()
}
