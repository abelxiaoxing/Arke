//! The Linux layer: what both display servers share, none of which is a window's (those are
//! GPUI's). Neutral data goes back to the app, which turns it into what it shows and starts.

pub mod bookmarks;
pub mod clipboard;
pub mod desktop;
pub mod desktop_settings;
pub mod elevate;
pub mod fsops;
pub(crate) mod ini;
pub mod locale;
pub mod metadata;
pub mod mounts;
pub mod net;
pub mod notifications;
pub mod plocate;
pub mod process;
pub mod recent;
pub mod secrets;
pub mod time;
pub mod trash;
pub mod user_dirs;
