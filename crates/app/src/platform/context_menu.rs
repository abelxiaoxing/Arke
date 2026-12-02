//! The system's context menu, read and invoked in this process. Arke itself never loads shell
//! extensions: `shell_host.rs` calls these in its helper process (`arke.exe --shell-host`), and in
//! Arke's own only when no helper can be started. Sessions, items and handlers are the menu's own
//! numbers, which only the process that read the menu understands.

#[cfg(windows)]
pub(crate) use super::windows::menu::{
    fill_submenu, flush_clipboard, invoke, query, query_handler, release, warm_send_to,
};
#[cfg(windows)]
pub(crate) use super::windows::menu_parts::handlers;

// Linux: the context menus of third-party programs (file managers' extensions) have no standard
// here, so there is no menu of the shell's: every call answers that there is none. Arke's own
// menu is drawn the same way on every system.

#[cfg(target_os = "linux")]
pub(crate) fn query(
    _paths: &[std::path::PathBuf],
    _background: bool,
    _extended: bool,
) -> Result<arke_platform::types::ShellMenu, arke_platform::error::PlatformError> {
    Err(arke_platform::error::PlatformError::Unsupported)
}

#[cfg(target_os = "linux")]
pub(crate) fn query_handler(
    _paths: &[std::path::PathBuf],
    _background: bool,
    _extended: bool,
    _handler: &crate::shell::MenuHandler,
    _group: u64,
) -> Result<arke_platform::types::ShellMenu, arke_platform::error::PlatformError> {
    Err(arke_platform::error::PlatformError::Unsupported)
}

#[cfg(target_os = "linux")]
pub(crate) fn handlers(
    _paths: &[std::path::PathBuf],
    _background: bool,
) -> Vec<crate::shell::MenuHandler> {
    Vec::new()
}

#[cfg(target_os = "linux")]
pub(crate) fn fill_submenu(
    _session: u64,
    _index: u32,
) -> Result<Vec<arke_platform::types::ShellMenuEntry>, arke_platform::error::PlatformError> {
    Err(arke_platform::error::PlatformError::Unsupported)
}

#[cfg(target_os = "linux")]
pub(crate) fn invoke(
    _session: u64,
    _id: u32,
    _client_point: (i32, i32),
    _owner: Option<crate::shell::WindowRef>,
) -> Result<(), arke_platform::error::PlatformError> {
    Err(arke_platform::error::PlatformError::Unsupported)
}

#[cfg(target_os = "linux")]
pub(crate) fn release(_session: u64) {}

#[cfg(target_os = "linux")]
pub(crate) fn flush_clipboard() {}

#[cfg(target_os = "linux")]
pub(crate) fn warm_send_to(_path: &std::path::Path) {}
