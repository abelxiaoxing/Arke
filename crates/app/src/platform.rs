//! The platform layer: what the rest of Arke asks of the operating system, under names that don't
//! say which one.
//!
//! Three kinds of seams:
//! - [`crate::shell::Shell`], for everything tests replace with a fake (file operations, the shell
//!   menu, places, icons...). [`SystemShell`] is the real one.
//! - [`sys`], for system queries tests don't need to replace (the UI language, double-click time,
//!   drive roots...): plain functions, built once per operating system with the same signatures.
//! - Facades for the larger pieces shared code drives, with their neutral types and the
//!   functions re-exported per operating system the same way: [`takeover`] ("Open folders in
//!   Arke"), [`tray`] (the notification area icon), [`http`] (update checks and downloads) and
//!   [`context_menu`] (the system's menu, read in the menu host process).
//!
//! Where the code is: the operating system's own code lives in the arke-platform crate
//! (`crates/platform`), which never depends on the app: its neutral types ([`types`], [`error`],
//! [`menu_handler`], [`paths`]) and, per system, a module of its own (`arke_platform::windows`).
//! What stays here is the glue that needs the app: the `Shell` impl, the facades, and the parts
//! of each system that use settings, the instance protocol, remote places, translated text or
//! GPUI (`windows.rs` and `windows/`). What the crate needs of the app is passed in (the
//! User-Agent, translated labels, settings read on demand, GPUI's drag and drop hooks). The
//! user-facing text for the crate's errors and failures is in `shell.rs`.
//!
//! Windows and Linux are implemented (`windows` and `linux`); modules that exist on Windows
//! only (the uninstaller, the legacy tools) are declared there alone and call
//! `crate::platform::windows` directly.

pub(crate) mod context_menu;
pub(crate) mod hotkey;
pub(crate) mod http;
pub(crate) mod sys;
pub(crate) mod takeover;
pub(crate) mod tray;
// The neutral parts, from the arke-platform crate.
pub(crate) use arke_platform::{disc, error, menu_handler, paths, types};
#[cfg(target_os = "linux")]
pub(crate) mod linux;
#[cfg(windows)]
pub(crate) mod windows;

/// The operating system's [`crate::shell::Shell`].
#[cfg(target_os = "linux")]
pub(crate) use linux::LinuxShell as SystemShell;
#[cfg(windows)]
pub(crate) use windows::WinShell as SystemShell;

/// Files a drop or the clipboard stands for that aren't on disk yet (an Outlook attachment, a
/// browser image, files in a zip folder, #206), read from their source while the drop is handled
/// and written out on a background thread (`platform/src/windows/virtual_drop.rs`).
#[cfg(target_os = "linux")]
pub(crate) use linux::pipe::VirtualDrop;
#[cfg(windows)]
pub(crate) use windows::virtual_drop::VirtualDrop;

/// The system's handle to dropped or copied data, which a [`VirtualDrop`] is taken from
/// (Windows: an `IDataObject`). Only the fake shell of the tests holds one.
#[cfg(all(windows, test))]
pub(crate) use ::windows::Win32::System::Com::IDataObject as DropData;
#[cfg(all(target_os = "linux", test))]
pub(crate) use linux::pipe::DropData;

pub(crate) use arke_platform::{DriveEvent, spawn_thread};

#[cfg(windows)]
/// What a drop of files dragged in from another program does to them, which its cursor shows
/// ([`sys::show_drop_effect`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DropEffect {
    Copy,
    Move,
    /// Shortcuts to them are made.
    Link,
}

/// Opens `url` in the program the desktop has for its scheme (the default browser, for a web
/// page), on a thread of its own: Windows' own call there, the desktop's association
/// (`x-scheme-handler/https`) on Linux. A failure is logged.
#[cfg(not(test))]
pub(crate) fn open_url(url: &str) {
    let url = url.to_owned();
    spawn_thread("open-url", move || {
        if let Err(error) = open_url_here(&url) {
            log::warn!("could not open {url}: {error}");
        }
    });
}

/// Opens a file with its default program, as double-clicking it in a file manager does. Like
/// [`open_url`]: on a thread of its own, a failure logged.
pub(crate) fn open_path(path: &std::path::Path) {
    let path = path.to_path_buf();
    spawn_thread("open-path", move || {
        if let Err(error) = open_path_here(&path) {
            log::warn!("could not open {}: {error}", path.display());
        }
    });
}

/// Windows opens anything with the name of a file or a URL the same way.
#[cfg(all(windows, not(test)))]
fn open_url_here(url: &str) -> std::io::Result<()> {
    std::process::Command::new("rundll32.exe")
        .args(["url.dll,FileProtocolHandler", url])
        .spawn()
        .map(|_| ())
}

#[cfg(windows)]
fn open_path_here(path: &std::path::Path) -> std::io::Result<()> {
    std::process::Command::new("rundll32.exe")
        .arg("url.dll,FileProtocolHandler")
        .arg(path)
        .spawn()
        .map(|_| ())
}

#[cfg(all(target_os = "linux", not(test)))]
fn open_url_here(url: &str) -> Result<(), arke_platform::linux::desktop::OpenError> {
    arke_platform::linux::desktop::open_url(url)
}

#[cfg(target_os = "linux")]
fn open_path_here(path: &std::path::Path) -> Result<(), arke_platform::linux::desktop::OpenError> {
    arke_platform::linux::desktop::open(path, path.is_dir())
}

/// The folders a whole-computer search leaves out until the user says otherwise: Linux's system
/// folders ([`sys::default_search_excluded`]); none on Windows, whose search has its own service.
#[cfg(target_os = "linux")]
pub(crate) use sys::default_search_excluded;

#[cfg(windows)]
pub(crate) fn default_search_excluded() -> Vec<std::path::PathBuf> {
    Vec::new()
}

/// Starts what the platform layer needs the UI thread for, before the first window opens.
#[cfg(target_os = "linux")]
pub(crate) fn start(cx: &mut gpui::App) {
    linux::start_clipboard(cx);
    crate::shell_prompts::start(cx);
    linux::follow_desktop_font();
}

#[cfg(windows)]
pub(crate) fn start(_cx: &mut gpui::App) {}

/// Whether a window can be shown before the app starts. Linux: the environment has to name a
/// display server, as GPUI would else start headless and open windows nobody sees (which is
/// for tests and daemons). Windows always can.
pub(crate) fn display_server() -> Result<(), String> {
    if !cfg!(target_os = "linux") || std::env::var_os("ZED_HEADLESS").is_some() {
        return Ok(());
    }
    let set = |name: &str| std::env::var_os(name).is_some_and(|value| !value.is_empty());
    if set("WAYLAND_DISPLAY") || set("DISPLAY") {
        return Ok(());
    }
    Err(
        "no display server is named: set WAYLAND_DISPLAY for a Wayland compositor or DISPLAY \
         for an X server to open a window"
            .to_owned(),
    )
}

/// The first Arke window is open: notes in the log which display server it is on, once. Linux
/// says `wayland` or `x11` from the platform's own connection (or `headless` with none); the
/// environment's variables are logged beside it as a diagnosis only.
pub(crate) fn first_window_open(cx: &gpui::App) {
    #[cfg(not(target_os = "linux"))]
    let _ = cx;
    #[cfg(target_os = "linux")]
    first_window_on_linux(cx);
}

#[cfg(target_os = "linux")]
fn first_window_on_linux(cx: &gpui::App) {
    static LOGGED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    if LOGGED.swap(true, std::sync::atomic::Ordering::Relaxed) {
        return;
    }
    let env = |name: &str| std::env::var(name).unwrap_or_else(|_| "-".into());
    log::info!(
        "display backend: {} (environment: XDG_SESSION_TYPE={}, WAYLAND_DISPLAY={}, DISPLAY={})",
        match cx.compositor_name() {
            "" => "unknown",
            name => name,
        },
        env("XDG_SESSION_TYPE"),
        env("WAYLAND_DISPLAY"),
        env("DISPLAY"),
    );
}
