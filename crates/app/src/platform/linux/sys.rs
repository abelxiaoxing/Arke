//! Linux system queries that need the app or GPUI; the rest of what the app asks the system is
//! `arke_platform::linux`, re-exported beside these in `platform/sys.rs`.
//!
//! A window is GPUI's here: where Windows acts on an `HWND` of Arke's (moving it, bringing it to
//! the front, darkening its frame), Linux gets no such handle and the call does nothing. What
//! is Windows' alone (the administrator's rights, the index service, the taskbar) answers that
//! it isn't there, in the way each caller expects (none, `false`, an error).

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use arke_platform::linux::{desktop, locale, process, time};

use crate::shell::WindowRef;

// Locale
pub(crate) use locale::{system_display_locale, text_locale, ui_locale, user_locale_name};

/// Current time and UTC offset, for date filters like `dm:today` in global search.
pub(crate) fn clock() -> arke_core::index_query::Clock {
    let now = SystemTime::now();
    let secs = now.duration_since(UNIX_EPOCH).map_or(0, |passed| {
        i64::try_from(passed.as_secs()).unwrap_or(i64::MAX)
    });
    arke_core::index_query::Clock {
        now: secs,
        utc_offset: time::utc_offset(now).unwrap_or(0),
    }
}

// System UI preferences

/// Whether menus underline their access keys without Alt pressed (Windows' setting): no Linux
/// desktop tells, so Arke follows Alt as everywhere else.
pub(crate) fn keyboard_cues_always() -> bool {
    false
}

/// GTK's `gtk-double-click-time` in milliseconds; its default, 400, where unset.
pub(crate) fn double_click_time() -> Duration {
    let ms = desktop::desktop_number("Settings", "gtk-double-click-time")
        .filter(|ms| *ms > 0.)
        .unwrap_or(400.);
    Duration::from_secs_f64(ms / 1000.)
}

/// GTK's `gtk-tooltip-timeout` in milliseconds (how long the pointer rests before something
/// shows); its default, 500, where unset.
pub(crate) fn mouse_hover_time() -> Duration {
    let ms = desktop::desktop_number("Settings", "gtk-tooltip-timeout")
        .filter(|ms| *ms > 0.)
        .unwrap_or(500.);
    Duration::from_secs_f64(ms / 1000.)
}

/// Whether the pointer event being handled came from a finger or a pen: GPUI reports the device
/// of none separately, and touch screens are rare on the desktop: a pointer is a pointer.
pub(crate) fn pointer_is_touch_or_pen() -> bool {
    false
}

/// Re-reads the desktop settings the widgets follow: whether the desktop animates. Tests keep
/// their own (forced) settings.
pub(crate) fn refresh_ui_settings() {
    if !cfg!(test) {
        crate::motion::set_system_setting(desktop::animations_enabled());
    }
}

/// [`refresh_ui_settings`], and the animation setting applied to GPUI, so every `with_animation`
/// skips to its end state when animations are off. Called at startup and whenever a window is
/// activated.
pub(crate) fn sync_ui_settings(cx: &mut gpui::App) {
    refresh_ui_settings();
    cx.set_reduce_motion(!crate::motion::enabled());
}

/// Mica is Windows 11's.
pub(crate) fn supports_mica() -> bool {
    false
}

/// The desktop's accent color: not read yet (each desktop keeps it its own way).
pub(crate) fn system_accent() -> Option<u32> {
    None
}

/// The window frame's dark or light shade is the compositor's (the window draws its own title
/// bar): nothing to set.
pub(crate) fn set_dark_frame(_window: WindowRef, _dark: bool) {}

// Arke's own windows

/// Requests other programs send to Arke's windows arrive as window messages on Windows
/// (`WM_COPYDATA`); Linux's window systems carry none between programs, so the integration API
/// answers through the resident process only. `handler` is never called.
pub(crate) fn serve_window_requests(
    _handler: impl Fn(isize, &[u8]) -> Option<Vec<u8>> + Send + Sync + 'static,
) {
}

/// Arke's windows front to back, as handles: Linux has none to give.
pub(crate) fn windows_front_to_back() -> Vec<isize> {
    Vec::new()
}

/// Brings Arke's window to the front over another program's: the compositor decides what gets
/// the front, and ignores it when another program has it. Nothing to do that GPUI didn't.
pub(crate) fn bring_to_front(_window: WindowRef, _also: Option<u32>) {}

/// Moves Arke's window onto another monitor: the window manager places windows on Linux. The
/// caller, which only resizes here, keeps the window where it is.
pub(crate) fn move_window(
    _window: WindowRef,
    _monitor: u64,
    _screen: gpui::Bounds<gpui::Pixels>,
    _bounds: gpui::Bounds<gpui::Pixels>,
) {
}

/// Restores a maximized window: GPUI exposes maximize only, and a Wayland client can't ask for
/// less through it. The window manager's own shortcuts still do.
pub(crate) fn restore_window(_window: WindowRef) {}

// Process and system

/// Whether background work should go on now (on Windows: not while a battery saver is on).
pub(crate) fn background_work_ok() -> bool {
    true
}

/// Lowers this thread's I/O priority for an index build: the kernel's I/O scheduler has classes
/// of its own that the C library doesn't expose portably, so the thread's `nice` value is what
/// [`process::set_thread_background_priority`] sets instead, where asked for.
pub(crate) fn lower_io_priority() {}

/// Starts the system's file manager on `target` for something Arke can't show: the targets are
/// Windows' (its virtual folders), which never come up here. `false`: nothing was started.
pub(crate) fn open_in_explorer(_target: &str) -> bool {
    false
}

// Drives
/// The system's disks by their mount points, for the search scope: the root file system, where
/// the system's folders are.
pub(crate) fn fixed_drive_roots() -> Vec<std::path::PathBuf> {
    vec![std::path::PathBuf::from("/")]
}

/// The network shares that are mounted: as the places they are mounted at.
pub(crate) fn network_drive_roots() -> Vec<std::path::PathBuf> {
    arke_platform::linux::mounts::mounts()
        .unwrap_or_default()
        .into_iter()
        .filter(arke_platform::linux::mounts::Mount::is_network)
        .map(|mount| mount.point)
        .collect()
}

/// Whether `path` is on a network share: the mount table says, without any network access.
pub(crate) fn is_network_path(path: &std::path::Path) -> bool {
    mount_of(path).is_some_and(|mount| mount.is_network())
}

/// The device behind a drive letter: Linux has no drive letters.
pub(crate) fn dos_device(_letter: char) -> Option<String> {
    None
}

pub(crate) use arke_platform::linux::net::LinuxNetProbe as SystemNetProbe;

// Remote places
/// Where remembered passwords go: nowhere yet. The freedesktop Secret Service is the place;
/// until Arke talks to it, "Remember" is ticked in vain and the log says so.
pub(crate) use arke_platform::linux::secrets::NoKeyring as SystemSecrets;

/// Phones and other portable devices: none until Arke reads the ones GVfs mounts.
pub(crate) use arke_remote::mtp::NoDevices as SystemPortable;

/// The HTTP transport for WebDAV: none on Linux yet (the system's certificate store and proxy
/// settings have no transport of Arke's here), so a WebDAV place answers that it can't connect.
pub(crate) fn webdav_transport() -> Option<std::sync::Arc<dyn arke_remote::dav::Transport>> {
    None
}

/// Whether a program has the file open: Linux doesn't lock files by default, and nothing
/// short of trying every program's table says, so nothing does.
pub(crate) fn file_in_use(_path: &std::path::Path) -> bool {
    false
}

/// Whether the system's cloud file API is there (Windows' Cloud Files API): no.
pub(crate) fn cloud_files_available() -> bool {
    false
}

// The Windows-only settings for the fast copy and recycle paths (TeraCopy's and Arke's own
// engine): nothing runs them here.
pub(crate) fn set_fast_copy(_on: bool) {}
pub(crate) fn set_fast_recycle(_on: bool) {}

/// What the system calls a file type with this extension (no dot), where some application is
/// associated with it ([`desktop::registered_type_name`]); the icon it registered: none read.
pub(crate) use desktop::registered_type_name;

pub(crate) fn registered_default_icon(_ext: &str) -> Option<String> {
    None
}

// Process and system, again: the Windows version (for the bug report page: Linux says none),
// whether the connection is metered (not read yet: NetworkManager's), and whether the system is
// shutting down (session managers tell their applications over D-Bus, which Arke doesn't hear
// yet).
pub(crate) fn windows_version() -> Option<(u32, u32, u32)> {
    None
}

pub(crate) fn connection_metered() -> bool {
    false
}

pub(crate) fn shutting_down() -> bool {
    false
}

// Tests: the profile folder's label.
#[cfg(test)]
pub(crate) fn profile_label(path: &std::path::Path) -> String {
    path.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .filter(|name| !name.trim().is_empty())
        .unwrap_or_default()
}

// Arke's process: priorities and memory, whether another runs, and waiting for it
pub(crate) use process::{
    allow_foreground, as_background_helper, attach_parent_console, cap_working_set, end_with_arke,
    has_visible_window, lift_working_set_cap, memory_use, on_crash, process_running,
    set_background_priority, set_memory_priority_low, set_thread_background_priority,
    trim_working_set, wait_for_process, without_any_console, without_console,
};

/// The search service (Windows: arke-indexd) isn't on Linux: nothing is installed, so there is
/// no version, no profiles, and the journal answers that it has nothing.
pub(crate) fn search_service_installed() -> bool {
    false
}

/// See [`search_service_installed`].
pub(crate) fn search_service_version() -> Option<String> {
    None
}

/// See [`search_service_installed`].
pub(crate) fn search_service_profiles() -> Option<arke_core::dirsize::Profiles> {
    None
}

/// The search service's journal where there is none: every root has no cursor, and nothing can
/// be followed or listed.
#[derive(Default)]
pub(crate) struct SearchServiceJournal;

#[cfg(target_os = "linux")]
impl SearchServiceJournal {
    /// The journal of the service that isn't there.
    pub(crate) fn new() -> Self {
        Self
    }
}

impl arke_core::journal::Journal for SearchServiceJournal {
    fn cursor(&self, _root: &std::path::Path) -> Option<arke_core::journal::Cursor> {
        None
    }

    fn follow(
        &self,
        _root: &std::path::Path,
        _from: arke_core::journal::Cursor,
        _on_event: arke_core::journal::JournalCallback,
    ) -> std::io::Result<Box<dyn Send>> {
        Err(std::io::ErrorKind::Unsupported.into())
    }
}

/// The user's security identifier, as the index service names users: Linux has none.
pub(crate) fn current_user_sid() -> Option<String> {
    None
}

/// Whether the drive `root` is on is a spinning disk, where two reads at once slow each other.
/// The kernel's word through `/sys`; unknown counts as not.
pub(crate) fn drive_seeks(root: &std::path::Path) -> bool {
    mount_of(root)
        .and_then(|mount| mount.rotational())
        .unwrap_or(false)
}

/// The folders a whole-computer search leaves out by default: the system's own, where the
/// user's files aren't (the kernel's interfaces, the boot loaders', the package managers', the
/// programs'). What the user mounted or keeps under `/home`, `/mnt`, `/media` and `/srv` is
/// searched.
pub(crate) fn default_search_excluded() -> Vec<std::path::PathBuf> {
    [
        "/bin",
        "/boot",
        "/dev",
        "/efi",
        "/etc",
        "/lib",
        "/lib32",
        "/lib64",
        "/lost+found",
        "/opt",
        "/proc",
        "/root",
        "/run",
        "/sbin",
        "/snap",
        "/sys",
        "/tmp",
        "/usr",
        "/var",
    ]
    .iter()
    .map(std::path::PathBuf::from)
    .collect()
}

/// The mount `path` is on.
fn mount_of(path: &std::path::Path) -> Option<arke_platform::linux::mounts::Mount> {
    let mounts = arke_platform::linux::mounts::mounts()?;
    arke_platform::linux::mounts::mount_of(&mounts, path).cloned()
}

/// Drives and devices coming and going: the mount table is watched, and a change is reported
/// like a drive letter coming or going, so every sidebar reads its places again.
pub(crate) fn watch_drives() -> flume::Receiver<arke_platform::DriveEvent> {
    let (tx, rx) = flume::unbounded();
    let (mount_changes, mounts_changed) = flume::unbounded();
    arke_platform::linux::mounts::watch(mount_changes);
    arke_platform::spawn_thread("drive-events", move || {
        while mounts_changed.recv().is_ok() {
            let _ = tx.send(arke_platform::DriveEvent::Changed);
        }
    });
    rx
}

// Arke's process: how it was started
pub(crate) use process::Plan as ElevationPlan;
pub(crate) use process::{plan as elevation_plan, run_elevated, start_unelevated};

/// Arke never starts inside an installer's Redirection Guard on Linux: there is nothing to
/// restart without, and the marker that the relaunched copy gets is never on the command line.
pub(crate) const RELAUNCHED_ARG: &str = "--arke-relaunched";

/// The Redirection Guard policy a settings file remembers: kept as it is, so a file copied
/// from Windows keeps its value and gives nothing back.
pub(crate) fn remembered_redirection_policy(stored: bool) -> bool {
    stored
}

/// See [`RELAUNCHED_ARG`]: no copy needs starting again, so `false`.
pub(crate) fn restart_unguarded(_by_policy: impl FnOnce() -> bool) -> bool {
    false
}

/// The platform's one-shot helper commands: none on Linux (`--pick-file`, `--com-check` are
/// Windows').
pub(crate) fn run_helper(_args: &[String]) -> Option<std::process::ExitCode> {
    None
}

/// What Linux needs before Arke's process ends: nothing.
pub(crate) fn before_quit() {}

/// What the Recycle Bin holds, for the first delete: no Recycle Bin here.
pub(crate) fn warm_up_recycle_bin() {}

#[cfg(not(test))]
pub(crate) fn read_media_details(
    path: &std::path::Path,
) -> Option<arke_core::media_info::MediaDetails> {
    arke_platform::linux::metadata::media_details(&super::real(path))
}

// Thumbnails and PDF pages made in this process by the system (the thumbnail host runs these in
// its helper): no provider on Linux yet, so a video has no thumbnail to show and a PDF no page.
pub(crate) fn make_video_thumbnail(
    _path: &std::path::Path,
    _max_side: u32,
) -> Option<arke_core::thumbs::Thumbnail> {
    None
}

pub(crate) fn render_pdf_page(
    _path: &std::path::Path,
    _page: u32,
    _max: (u32, u32),
) -> Result<crate::shell::PdfRender, crate::shell::ShellError> {
    Err(crate::shell::ShellError::NotOnThisSystem)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_clock_has_the_local_offset() {
        let clock = clock();
        assert!(clock.now > 1_700_000_000);
        assert_eq!(clock.utc_offset % 60, 0);
        assert!(clock.utc_offset.abs() <= 14 * 3600);
    }

    /// What is Windows' alone says no, each in the shape its caller reads.
    #[test]
    fn the_settings_have_defaults_and_the_rest_says_no() {
        assert!(double_click_time() > Duration::ZERO);
        assert!(mouse_hover_time() > Duration::ZERO);
        assert!(!keyboard_cues_always());
        assert!(!pointer_is_touch_or_pen());
        assert!(!supports_mica());
        assert_eq!(system_accent(), None);
        assert!(windows_front_to_back().is_empty());
        assert!(background_work_ok());
        assert!(!open_in_explorer("shell:::{CLSID}"));
        assert_eq!(search_service_version(), None);
        assert!(search_service_profiles().is_none());
        assert!(!search_service_installed());
        assert_eq!(current_user_sid(), None);
        assert_eq!(elevation_plan(), ElevationPlan::Normal);
        assert!(!start_unelevated(ElevationPlan::Normal));
        assert!(!restart_unguarded(|| true));
        assert!(run_helper(&["arke".into(), "--pick-file".into()]).is_none());
        before_quit();
        warm_up_recycle_bin();
        assert!(make_video_thumbnail(std::path::Path::new("/x"), 64).is_none());
        assert!(render_pdf_page(std::path::Path::new("/x"), 0, (64, 64)).is_err());
        assert_eq!(
            process::run_elevated(std::path::Path::new("/bin/true"), ""),
            Err(process::ElevateError::Unavailable)
        );
        assert_eq!(cap_working_set(1024), None);
        assert!(lift_working_set_cap(0, 0).is_ok());
        let journal = SearchServiceJournal;
        assert!(arke_core::journal::Journal::cursor(&journal, std::path::Path::new("/")).is_none());
        // The mount table is watched from here on: the receiver stays open.
        let _events = watch_drives();
    }
}
