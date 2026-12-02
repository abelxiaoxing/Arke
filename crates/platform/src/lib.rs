//! Arke's operating system layer: what the app asks of the system, without the app.
//!
//! The neutral part, built for every system: the data the app and this layer hand each other
//! ([`types`], [`menu_handler`]), what calls fail with ([`error`], [`http`]), where Arke keeps
//! its files ([`paths`]), and the requests the system sends ([`takeover`], [`tray`]). The user-facing
//! text for all of it is the app's. Each system's own part sits in a module of its own:
//! `windows`, and `linux` for Linux (both display servers).
//!
//! This crate never depends on the app (arke-app) or on GPUI: what it needs of them (settings,
//! translated words, the version, GPUI's drag and drop hooks) is passed in.

// Tests may unwrap and panic.
#![cfg_attr(
    test,
    expect(clippy::unwrap_used, reason = "a failing test should stop right there")
)]
// The tests that `expect`, return a `Result` with an `unwrap` in it and `panic` are Windows' so far.
#![cfg_attr(
    all(test, windows),
    expect(
        clippy::expect_used,
        clippy::unwrap_in_result,
        clippy::panic,
        reason = "a failing test should stop right there"
    )
)]
pub mod disc;
pub mod error;
pub mod hotkey;
pub mod http;
/// The Linux layer: default applications, the locale, mounts, local time.
#[cfg(target_os = "linux")]
pub mod linux;
pub(crate) mod locales;
pub mod menu_handler;
pub mod paths;
pub mod takeover;
pub mod tray;
pub mod types;
#[cfg(windows)]
pub mod windows;

/// Starts a named thread for `f`; a thread that can't be started is logged, and `f` dropped.
pub fn spawn_thread(name: &str, f: impl FnOnce() + Send + 'static) {
    if let Err(err) = std::thread::Builder::new().name(name.into()).spawn(f) {
        log::error!("failed to spawn thread {name}: {err}");
    }
}

/// A drive or a device came or went (Windows: `windows::devnotify`); sent to the UI thread.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DriveEvent {
    /// The drive is being removed or dismounted: tabs showing it should move away.
    Leaving(std::path::PathBuf),
    /// A drive letter came or went (a USB drive plugged in or pulled out): the sidebar's drive
    /// list is read again (#330).
    Changed,
    /// A phone or other portable device came or went: the phone list is read again (#292).
    Phones,
}
