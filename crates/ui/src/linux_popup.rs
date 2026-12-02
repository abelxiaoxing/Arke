//! Linux side of menus in their own windows (`popup.rs`): the X11 part. Wayland needs nothing
//! here: its compositor places a popup from the anchor `popup.rs` gives it, sizes it with the
//! window, and keeps the input of a fading one (see `popup.rs`).

use std::ffi::OsStr;
use std::sync::OnceLock;

use parking_lot::Mutex;
use x11rb::connection::Connection as _;
use x11rb::protocol::randr;
use x11rb::protocol::shape;
use x11rb::protocol::xproto;
use x11rb::rust_connection::RustConnection;

use crate::popup::{Monitor, ScreenRect};

/// The X server of `DISPLAY`, connected once on first use. A connection of Arke's own, not
/// GPUI's: a window id is the server's, so any client may move or map one. This one is pure
/// Rust (`x11rb::rust_connection`), so nothing here needs libxcb at build time.
static CONNECTION: OnceLock<Mutex<Option<RustConnection>>> = OnceLock::new();

/// Runs `f` on the connection to `display` (`None`: there is none), and its answer.
fn with_server<T>(
    display: Option<&OsStr>,
    f: impl FnOnce(&RustConnection) -> Option<T>,
) -> Option<T> {
    let display = display.filter(|display| !display.is_empty())?;
    let display = display.to_string_lossy().into_owned();
    let connection = CONNECTION.get_or_init(|| Mutex::new(None));
    let mut slot = connection.lock();
    if slot.is_none() {
        // A display that refuses the connection (its server is gone) is as good as none.
        *slot = x11rb::connect(Some(&display))
            .ok()
            .map(|(connection, _)| connection);
    }
    slot.as_ref().and_then(f)
}

fn display() -> Option<std::ffi::OsString> {
    std::env::var_os("DISPLAY")
}

/// Every monitor with its area in X screen pixels, the pixels windows are placed in. A monitor
/// is its own work area: X11 tells the work area of the whole screen only. `scale` is the scale
/// GPUI laid the owner's window out with.
#[cfg_attr(
    any(test, feature = "test-support"),
    expect(dead_code, reason = "tests place menus on monitors of their own")
)]
pub(crate) fn monitors(scale: f32) -> Vec<Monitor> {
    monitors_on(display().as_deref(), scale)
}

fn monitors_on(display: Option<&OsStr>, scale: f32) -> Vec<Monitor> {
    with_server(display, |connection| {
        let root = connection.setup().roots.first()?.root;
        let reply = randr::get_monitors(connection, root, true)
            .ok()?
            .reply()
            .ok()?;
        Some(
            reply
                .monitors
                .iter()
                .map(|monitor| {
                    let bounds = ScreenRect::new(
                        i32::from(monitor.x),
                        i32::from(monitor.y),
                        i32::from(monitor.width),
                        i32::from(monitor.height),
                    );
                    Monitor {
                        bounds,
                        work: bounds,
                        scale,
                    }
                })
                .collect(),
        )
    })
    .unwrap_or_default()
}

/// Puts popup window `window` at `frame` (X screen pixels) above the other windows and shows
/// it. Run from a task, not while GPUI is drawing or dispatching.
pub(crate) fn move_popup(window: u32, frame: ScreenRect) {
    let moved = with_server(display().as_deref(), |connection| {
        let changes = xproto::ConfigureWindowAux::new()
            .x(frame.left)
            .y(frame.top)
            .width(frame.width().max(1) as u32)
            .height(frame.height().max(1) as u32)
            // Above Arke's window, which the window manager may have raised since the menu
            // opened. An override-redirect window is no window manager's, so this is ours to do.
            .stack_mode(xproto::StackMode::ABOVE);
        xproto::configure_window(connection, window, &changes).ok()?;
        // No-op once mapped: the popup opens hidden (`WindowOptions::show`) and is shown where it
        // is first placed. The server tells GPUI of the map, as of any window's.
        xproto::map_window(connection, window).ok()?;
        connection.flush().ok()
    });
    // Logged only: a popup closed meanwhile has a stale id, and there is nothing to retry.
    if moved != Some(()) {
        log::debug!("could not move a popup window on X11");
    }
}

/// Lets the mouse through popup window `window` to Arke's window below it (a menu fading out):
/// an empty input area.
pub(crate) fn pass_mouse_through(window: u32) {
    let passed = with_server(display().as_deref(), |connection| {
        shape::rectangles(
            connection,
            shape::SO::SET,
            shape::SK::INPUT,
            xproto::ClipOrdering::UNSORTED,
            window,
            0,
            0,
            &[],
        )
        .ok()?;
        connection.flush().ok()
    });
    if passed != Some(()) {
        log::debug!("could not let the mouse through a popup window on X11");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// With no display named (Wayland alone) there are no monitors, whichever machine runs this:
    /// the test names none, so it never reaches the X server of the desktop it runs on.
    #[test]
    fn without_a_display_there_are_no_monitors() {
        assert!(monitors_on(None, 1.).is_empty());
        assert!(monitors_on(Some(OsStr::new("")), 1.).is_empty());
    }
}
