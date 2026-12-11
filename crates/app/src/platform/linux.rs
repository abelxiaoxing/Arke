//! Linux glue between the app and `arke_platform::linux`: the operating system's `Shell`, and
//! the system queries that need the app or GPUI. Both display servers share all of it: a window
//! is GPUI's.
//!
//! What has no Linux counterpart yet (the Windows shell's own file operations and menus, the
//! resident process, the taskbar) answers `ShellError::NotOnThisSystem` or does nothing, so the
//! menu, the shortcuts and the command palette all say the same of a command. Nothing answers
//! success without doing what it says.

mod autostart;
pub(crate) mod default_manager;
pub(crate) mod elevate;
pub(crate) mod executable_picker;
pub(crate) mod file_ops;
pub(crate) mod icons;
pub(crate) mod menu;
pub(crate) mod pipe;
pub(crate) mod recent;
pub(crate) mod shortcuts;
pub(crate) mod sys;
pub(crate) mod tray;
mod wayland_clipboard;

pub(crate) use file_ops::run_template as run_template_file_op;

use std::borrow::Cow;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::{Arc, OnceLock};
use std::time::SystemTime;

use arke_platform::linux::mounts::Mount;
use arke_platform::linux::user_dirs::UserDir;
use arke_platform::linux::{desktop, locale, mounts, time, user_dirs};
use gpui::ClipboardItem;
use rust_i18n::t;

use crate::shell::{
    ClipboardFiles, FileDetails, FileOp, KnownFolder, OpOutcome, Place, PlaceKind, Shell,
    ShellError, ShellMenuLoad, VolumeInfo,
};

use arke_platform::linux::clipboard;
pub(crate) use arke_platform::linux::desktop_settings;

/// The operating system's [`Shell`] on Linux.
pub(crate) struct LinuxShell;

/// What `Shell::set_clipboard_text` queues from a background thread, for the UI thread to write:
/// GPUI's clipboard is the UI thread's. Set when the app starts ([`start_clipboard`]).
static CLIPBOARD: OnceLock<flume::Sender<ClipboardItem>> = OnceLock::new();

/// Starts writing the clipboard text `Shell::set_clipboard_text` queues, on the UI thread, for
/// as long as the app runs. UI thread.
pub(crate) fn start_clipboard(cx: &mut gpui::App) {
    wayland_clipboard::start(cx);
    let (tx, rx) = flume::unbounded::<ClipboardItem>();
    if CLIPBOARD.set(tx).is_err() {
        return;
    }
    let executor = cx.foreground_executor();
    let cx = cx.to_async();
    executor
        .spawn(async move {
            while let Ok(item) = rx.recv_async().await {
                cx.update(|cx| cx.write_to_clipboard(item));
            }
        })
        .detach();
}

/// The desktop's interface font as the UI font, where it names one and the user hasn't chosen a
/// font (the choice is the platform's default, so the setting stays empty). Startup, once.
pub(crate) fn follow_desktop_font() {
    let desktop = desktop_settings::Desktop::probe();
    let Some(font) = desktop.ui_font.as_deref().map(font_family) else {
        return;
    };
    arke_ui::theme::set_platform_font(&font);
}

/// The family of a font specification: "Cantarell 11" is "Cantarell".
fn font_family(spec: &str) -> String {
    match spec.rsplit_once(' ') {
        Some((family, size)) if size.chars().all(|c| c.is_ascii_digit()) => family.to_owned(),
        _ => spec.to_owned(),
    }
}

/// A mounted file system as the sidebar lists it.
fn place(mount: &Mount) -> Place {
    let remote = mount.is_network();
    // Asked of a local disk only: a network share or a disc can block, or wake for it.
    let space = (!remote).then(|| mounts::space(&mount.point)).flatten();
    Place {
        // As Explorer does: the name, then where it is.
        label: format!("{} ({})", mount.label(), mount.point.display()),
        path: mount.point.clone(),
        kind: PlaceKind::Drive { remote, space },
    }
}

// Published by the places worker, deepest mount first. Rendering and drag hover do no I/O.
static MOUNTS: parking_lot::RwLock<Vec<(PathBuf, MountKind)>> =
    parking_lot::RwLock::new(Vec::new());

#[derive(Clone, Copy, PartialEq, Eq)]
enum MountKind {
    Local,
    Remote,
    Optical,
    Other,
}

fn media_local(mounts: &[(PathBuf, MountKind)], path: &Path) -> Option<bool> {
    match mounts.iter().find(|(point, _)| path.starts_with(point))?.1 {
        MountKind::Local => Some(true),
        MountKind::Remote => Some(false),
        MountKind::Optical | MountKind::Other => None,
    }
}

fn same_mount(mounts: &[(PathBuf, MountKind)], sources: &[PathBuf], dest: &Path) -> bool {
    let index = |path: &Path| {
        let path = real(path);
        mounts.iter().position(|(point, _)| path.starts_with(point))
    };
    index(dest).is_some_and(|target| sources.iter().all(|p| index(p) == Some(target)))
}

/// The mounted file systems the sidebar lists ([`mounts::drives`]), with the shares a desktop's
/// own virtual file system has mounted under one folder (GVfs, KIO's fuse layer) each in its
/// row: the row of the folder itself would be one path with all of them inside.
fn drives() -> Vec<Place> {
    let mut places = Vec::new();
    let mounts = mounts::mounts().unwrap_or_default();
    *MOUNTS.write() = mounts
        .iter()
        .map(|mount| {
            let kind = if mount.is_network() {
                MountKind::Remote
            } else if mount.is_optical() {
                MountKind::Optical
            } else if mount.is_local_disk() {
                MountKind::Local
            } else {
                MountKind::Other
            };
            (mount.point.clone(), kind)
        })
        .collect();
    for mount in mounts::drives_from(mounts) {
        if let Some(shares) = virtual_shares(&mount) {
            places.extend(shares);
        } else {
            places.push(place(&mount));
        }
    }
    places
}

/// The shares under a GVfs or KIO fuse mount, when it has any: each folder whose name says what
/// it is (`smb-share:server=nas,share=docs`), labeled as GNOME Files and Dolphin do.
fn virtual_shares(mount: &Mount) -> Option<Vec<Place>> {
    if !matches!(mount.kind.as_str(), "fuse.gvfsd-fuse" | "fuse.kio-fuse") {
        return None;
    }
    let read = std::fs::read_dir(&mount.point).ok()?;
    let shares: Vec<Place> = read
        .flatten()
        .filter(|entry| entry.file_name().to_string_lossy().contains(':'))
        .map(|entry| {
            let name = entry.file_name().to_string_lossy().into_owned();
            Place {
                label: share_label(&name),
                path: entry.path(),
                kind: PlaceKind::Drive {
                    remote: true,
                    space: None,
                },
            }
        })
        .collect();
    (!shares.is_empty()).then_some(shares)
}

/// "docs on nas" for `smb-share:server=nas,share=docs`; "Pictures" for `sftp:host=server,path=/x`
/// (the folder, when the name has a path); the scheme otherwise.
fn share_label(name: &str) -> String {
    let (scheme, rest) = name.split_once(':').unwrap_or((name, ""));
    let mut fields: Vec<(&str, &str)> = rest
        .split(',')
        .filter_map(|part| part.split_once('='))
        .collect();
    let mut take = |keys: &[&str]| {
        keys.iter().find_map(|key| {
            fields
                .iter()
                .position(|(k, _)| k == key)
                .map(|at| fields.remove(at).1.to_owned())
        })
    };
    let mut label = take(&["share", "path", "dir"]).map_or_else(
        || scheme.to_owned(),
        |value| value.rsplit('/').next().unwrap_or(&value).to_owned(),
    );
    if let Some(server) = take(&["server", "host"]) {
        label = format!("{label} on {server}");
    }
    label
}

/// The path as the file system has it: a path made of listed names keeps the bytes of names that
/// are no character in a text form (`arke_core::name`), which is undone before the system is
/// asked for the file.
fn real(path: &Path) -> Cow<'_, Path> {
    arke_core::name::decode_path(path)
}

/// What [`Shell::open`] starts for `path`: the application the desktop opens it with, and what
/// it is given, the file's own path among it.
fn opening(path: &Path) -> Result<(desktop::Application, Vec<desktop::Target>, bool), ShellError> {
    let path = real(path);
    let is_dir = path.is_dir();
    let dirs = desktop::Dirs::from_env();
    let application = desktop::default_for(&path, is_dir, &dirs, &locale::desktop_locale())
        .map_err(open_error)?;
    Ok((
        application,
        vec![desktop::Target::File(path.into_owned())],
        is_dir,
    ))
}

/// The mount `path` is on, as a value (the table is read for each question: it is small).
fn mount_of(path: &Path) -> Option<Mount> {
    let mounts = mounts::mounts()?;
    mounts::mount_of(&mounts, path).cloned()
}

impl Shell for LinuxShell {
    fn load_places(&self) -> Vec<Place> {
        debug_assert!(
            !arke_core::fs::is_ui_thread(),
            "load_places must not run on the UI thread"
        );
        let mut places = Vec::new();
        let Some(home) = std::env::var_os("HOME").map(PathBuf::from) else {
            return places;
        };
        // The profile folder is labelled with its own name, so it isn't confused with the Home
        // page.
        let label = home
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .filter(|name| !name.trim().is_empty())
            .unwrap_or_else(|| t!("place.profile").into_owned());
        places.push(Place {
            label,
            path: home,
            kind: PlaceKind::Folder(KnownFolder::Profile),
        });
        let folders: [(UserDir, &str, KnownFolder); 6] = [
            (UserDir::Desktop, "place.desktop", KnownFolder::Desktop),
            (UserDir::Download, "place.downloads", KnownFolder::Downloads),
            (
                UserDir::Documents,
                "place.documents",
                KnownFolder::Documents,
            ),
            (UserDir::Pictures, "place.pictures", KnownFolder::Pictures),
            (UserDir::Music, "place.music", KnownFolder::Music),
            (UserDir::Videos, "place.videos", KnownFolder::Videos),
        ];
        for (dir, label, known) in folders {
            // Only where the desktop made the folder and the user kept it.
            if let Some(path) = user_dirs::user_dir(dir) {
                places.push(Place {
                    label: t!(label).into_owned(),
                    path,
                    kind: PlaceKind::Folder(known),
                });
            }
        }
        places.extend(drives());
        places
    }

    fn open(&self, path: &Path, _sort: Option<arke_core::SortSpec>) -> Result<(), ShellError> {
        debug_assert!(
            !arke_core::fs::is_ui_thread(),
            "open must not run on the UI thread"
        );
        // The viewer's folder order of Windows has no counterpart here.
        let (application, targets, is_dir) = match opening(path) {
            Err(ShellError::NoDefaultApp) if real(path).is_file() => return choose_app(&real(path)),
            other => other?,
        };
        application.open(&targets).map_err(open_error)?;
        if !is_dir && let Some(desktop::Target::File(path)) = targets.first() {
            recent::record(path);
        }
        Ok(())
    }

    fn recent_files_enabled(&self) -> bool {
        debug_assert!(
            !arke_core::fs::is_ui_thread(),
            "recent_files_enabled must not run on the UI thread"
        );
        recent::enabled()
    }

    fn recent_files(&self, limit: usize) -> Vec<crate::home::RecentFile> {
        debug_assert!(
            !arke_core::fs::is_ui_thread(),
            "recent_files must not run on the UI thread"
        );
        recent::recent_files(limit)
    }

    fn expand_env(&self, input: &str) -> String {
        let trimmed = input.trim();
        let input = match trimmed.strip_prefix('~') {
            // `~` and `~/...`: the home folder.
            Some(rest) => std::env::var_os("HOME").map_or_else(
                || trimmed.to_owned(),
                |home| format!("{}{rest}", PathBuf::from(home).display()),
            ),
            None => trimmed.to_owned(),
        };
        if input.contains('$') {
            expand_variables(&input)
        } else {
            input
        }
    }

    fn format_time(&self, at: SystemTime) -> String {
        let Some([year, month, day, hour, minute, ..]) = time::local_parts(at) else {
            return String::new();
        };
        format!("{year:04}-{month:02}-{day:02} {hour:02}:{minute:02}")
    }

    fn format_time_short(&self, at: SystemTime) -> String {
        short_time(at, SystemTime::now())
    }

    fn file_op(
        &self,
        op: &FileOp,
        _owner: Option<crate::shell::WindowRef>,
    ) -> Result<OpOutcome, ShellError> {
        file_ops::run(op, None, false).0
    }

    fn file_op_undoable(
        &self,
        op: &FileOp,
        _owner: Option<crate::shell::WindowRef>,
    ) -> (Result<OpOutcome, ShellError>, Option<crate::shell::Undo>) {
        file_ops::run(op, None, false)
    }

    fn verifies_copies(&self) -> bool {
        true
    }

    fn file_op_tracked(
        &self,
        op: &FileOp,
        _owner: Option<crate::shell::WindowRef>,
        progress: &Arc<arke_platform::types::OpProgress>,
    ) -> (Result<OpOutcome, ShellError>, Option<crate::shell::Undo>) {
        match op {
            FileOp::Copy { .. } | FileOp::Move { .. } => {
                file_ops::run_settled(&crate::shell::SettledOp::unchecked(op.clone()), progress)
            }
            _ => file_ops::run(op, Some(progress), file_ops::verify()),
        }
    }

    fn file_op_settled(
        &self,
        op: &crate::shell::SettledOp,
        _owner: Option<crate::shell::WindowRef>,
        progress: &Arc<arke_platform::types::OpProgress>,
    ) -> (Result<OpOutcome, ShellError>, Option<crate::shell::Undo>) {
        file_ops::run_settled(op, progress)
    }

    fn undo(
        &self,
        undo: &crate::shell::Undo,
        _owner: Option<crate::shell::WindowRef>,
    ) -> Result<OpOutcome, ShellError> {
        file_ops::undo(undo, None)
    }

    fn undo_tracked(
        &self,
        undo: &crate::shell::Undo,
        _owner: Option<crate::shell::WindowRef>,
        progress: &Arc<arke_platform::types::OpProgress>,
    ) -> Result<OpOutcome, ShellError> {
        file_ops::undo(undo, Some(progress))
    }

    fn set_clipboard_files(&self, files: &ClipboardFiles) -> Result<u32, ShellError> {
        let files = ClipboardFiles {
            cut: files.cut,
            paths: files.paths.iter().map(|p| real(p).into_owned()).collect(),
        };
        if let Some(clipboard) = wayland_clipboard::active() {
            return clipboard.set(files).map_err(ShellError::Io);
        }
        clipboard::set(&files)
            .map(|seq| u32::try_from(seq).unwrap_or(u32::MAX))
            .map_err(ShellError::Io)
    }

    fn clipboard_files(&self) -> Result<Option<(ClipboardFiles, u32)>, ShellError> {
        let found = if let Some(clipboard) = wayland_clipboard::active() {
            clipboard.get()?
        } else {
            clipboard::get()?.map(|(files, seq)| (files, u32::try_from(seq).unwrap_or(u32::MAX)))
        };
        Ok(found.map(|(mut files, seq)| {
            files.paths = files
                .paths
                .iter()
                .map(|p| arke_core::name::encode_path(p))
                .collect();
            (files, seq)
        }))
    }

    fn clear_clipboard_if(&self, seq: u32) {
        if let Some(clipboard) = wayland_clipboard::active() {
            clipboard.clear_if(seq);
        } else {
            clipboard::clear_if(u64::from(seq));
        }
    }

    fn clipboard_seq(&self) -> u32 {
        wayland_clipboard::active().map_or_else(
            || u32::try_from(clipboard::seq()).unwrap_or(u32::MAX),
            wayland_clipboard::Clipboard::sequence,
        )
    }

    fn clipboard_has_files(&self) -> bool {
        wayland_clipboard::active().map_or_else(
            clipboard::has_files,
            wayland_clipboard::Clipboard::has_files,
        )
    }

    fn recycle_bin(
        &self,
        found: &mut dyn FnMut(Vec<crate::shell::RecycledItem>) -> bool,
    ) -> Result<(), ShellError> {
        file_ops::recycle_bin(arke_platform::linux::trash::trash_dirs(), found);
        Ok(())
    }

    fn recycle_restore(
        &self,
        items: &[crate::shell::RecycledItem],
        _owner: Option<crate::shell::WindowRef>,
    ) -> Result<OpOutcome, ShellError> {
        let back = items
            .iter()
            .map(|item| arke_platform::types::PutBack {
                now: item.now.clone(),
                parent: item.from.clone(),
                name: item.name.clone(),
            })
            .collect();
        file_ops::undo(&crate::shell::Undo::PutBack(back), None)
    }

    fn recycle_purge(
        &self,
        items: &[crate::shell::RecycledItem],
        progress: &arke_platform::types::OpProgress,
    ) -> Result<OpOutcome, ShellError> {
        let all = arke_platform::linux::trash::list();
        let mut failed = Vec::new();
        progress
            .work_total
            .store(items.len() as u64, Ordering::Relaxed);
        for item in items {
            if progress.cancel.load(Ordering::Relaxed) {
                return Err(ShellError::Stopped {
                    partial: None,
                    failed,
                });
            }
            let Some(found) = all.iter().find(|t| file_ops::trash_id(t) == item.now) else {
                failed.push(arke_platform::types::ItemFailure {
                    path: item.from.clone(),
                    reason: arke_core::failure::FailReason::Gone,
                    detail: String::from("not in the trash any more"),
                    holders: Vec::new(),
                });
                continue;
            };
            if let Err(error) = arke_platform::linux::trash::purge(found) {
                failed.push(arke_platform::types::ItemFailure {
                    path: item.from.clone(),
                    reason: arke_core::failure::FailReason::Other,
                    detail: error.to_string(),
                    holders: Vec::new(),
                });
            }
            progress.done.fetch_add(1, Ordering::Relaxed);
            progress.work_done.fetch_add(1, Ordering::Relaxed);
        }
        if failed.is_empty() {
            Ok(OpOutcome::Done)
        } else {
            Err(ShellError::Items { failed })
        }
    }

    fn is_optical(&self, root: &Path) -> bool {
        MOUNTS
            .read()
            .iter()
            .any(|(point, kind)| *kind == MountKind::Optical && point == root)
    }

    fn disc_media(&self, root: &Path) -> crate::shell::DiscMedia {
        // Linux lists mounted volumes. A blank disc (or an empty drive) has no mount point.
        if mount_of(root).is_some_and(|m| m.point == root && m.is_optical()) {
            crate::shell::DiscMedia::Readable
        } else {
            crate::shell::DiscMedia::NotOptical
        }
    }

    fn media_details(
        &self,
        path: &Path,
    ) -> Result<Option<arke_core::media_info::MediaDetails>, ShellError> {
        debug_assert!(!arke_core::fs::is_ui_thread());
        crate::thumb_host::media_details(path).map_err(|e| ShellError::Host(e.to_string()))
    }

    fn same_drag_mount(&self, sources: &[PathBuf], dest: &Path) -> bool {
        same_mount(&MOUNTS.read(), sources, dest)
    }

    fn cached_media_local(&self, path: &Path) -> Option<bool> {
        media_local(&MOUNTS.read(), &real(path))
    }

    fn is_local_disk(&self, path: &Path) -> bool {
        debug_assert!(!arke_core::fs::is_ui_thread());
        mount_of(&real(path)).is_some_and(|mount| mount.is_local_disk())
    }

    fn is_fixed_disk(&self, path: &Path) -> bool {
        debug_assert!(!arke_core::fs::is_ui_thread());
        mount_of(&real(path))
            .is_some_and(|mount| mount.is_local_disk() && mount.removable() != Some(true))
    }

    fn has_recycle_bin(&self, path: &Path) -> bool {
        // The desktop's Trash where the file system has one (the home one, or one at the root of
        // the file system that is ours to make); a read-only or foreign file system has none, and
        // deleting there is for good after Arke asks.
        arke_platform::linux::trash::can_trash(&real(path))
    }

    fn file_icon(&self, _path: &Path, _size: u32) -> Option<arke_core::thumbs::Thumbnail> {
        None
    }

    fn shell_menu(
        &self,
        paths: &[PathBuf],
        background: bool,
        _extended: bool,
    ) -> Result<crate::shell::ShellMenu, ShellError> {
        Ok(menu::read(paths, background))
    }

    fn shell_menu_load(&self) -> ShellMenuLoad {
        ShellMenuLoad::WhenAvailable
    }

    fn invoke_shell_menu(
        &self,
        session: u64,
        id: u32,
        _client_point: (i32, i32),
        _owner: Option<crate::shell::WindowRef>,
    ) -> Result<(), ShellError> {
        menu::invoke(session, id)
    }

    fn release_shell_menu(&self, session: u64) {
        menu::release(session);
    }

    fn open_with_apps(&self, path: Option<&Path>) -> Option<Vec<crate::explorer::OpenWithApp>> {
        path.map(menu::open_with)
    }

    fn set_clipboard_text(&self, text: &str) -> Result<(), ShellError> {
        // Written by the UI thread ([`start_clipboard`]): the clipboard is its own.
        CLIPBOARD
            .get()
            .and_then(|queue| queue.send(ClipboardItem::new_string(text.to_owned())).ok())
            .map_or(Err(ShellError::NotOnThisSystem), |()| Ok(()))
    }

    fn reveal_in_explorer(&self, path: &Path, select: bool) -> Result<(), ShellError> {
        debug_assert!(!arke_core::fs::is_ui_thread());
        let Some(folder) = path
            .parent()
            .filter(|folder| !folder.as_os_str().is_empty())
        else {
            return Err(ShellError::NotOnThisSystem);
        };
        // The desktop's file manager is asked to show the file selected over D-Bus
        // (org.freedesktop.FileManager1); where none answers, the folder opens.
        if select && arke_platform::linux::desktop::show_in_file_manager(&real(path)).is_ok() {
            return Ok(());
        }
        if select {
            log::info!(
                "reveal: opening the folder of {}; no file manager answered on D-Bus",
                path.display()
            );
        }
        let (application, targets, _) = opening(folder)?;
        application.open(&targets).map_err(open_error)
    }

    fn decode_ansi(&self, bytes: &[u8]) -> String {
        // No ANSI code page here: a text that isn't UTF-8 keeps as much as Unicode can hold.
        String::from_utf8_lossy(bytes).into_owned()
    }

    fn local_parts(&self, at: SystemTime) -> Option<[u16; 6]> {
        time::local_parts(at)
    }

    fn default_app(&self, path: &Path) -> Option<String> {
        debug_assert!(!arke_core::fs::is_ui_thread());
        let path = real(path);
        let dirs = desktop::Dirs::from_env();
        desktop::default_for(&path, path.is_dir(), &dirs, &locale::desktop_locale())
            .ok()
            .map(|application| application.name)
    }

    fn volume_info(&self, root: &Path) -> Option<VolumeInfo> {
        debug_assert!(!arke_core::fs::is_ui_thread());
        let mount = mount_of(&real(root))?;
        Some(VolumeInfo {
            label: mount.label(),
            file_system: mount.kind,
            cluster: mounts::block_size(root).unwrap_or(0),
        })
    }

    fn disk_spaces(&self, roots: &[PathBuf]) -> Vec<(PathBuf, (u64, u64))> {
        debug_assert!(!arke_core::fs::is_ui_thread());
        roots
            .iter()
            .filter_map(|root| mounts::space(&real(root)).map(|space| (root.clone(), space)))
            .collect()
    }

    fn file_details(&self, path: &Path) -> FileDetails {
        debug_assert!(!arke_core::fs::is_ui_thread());
        arke_platform::linux::metadata::file_details(&real(path))
    }

    fn solid_state(&self, path: &Path) -> bool {
        debug_assert!(!arke_core::fs::is_ui_thread());
        mount_of(&real(path))
            .and_then(|mount| mount.rotational())
            .is_some_and(|rotational| !rotational)
    }

    fn drive_key(&self, path: &Path) -> String {
        // Jobs on one mounted file system run one after another.
        mount_of(&real(path)).map_or_else(String::new, |mount| {
            mount.point.to_string_lossy().into_owned()
        })
    }

    fn open_terminal(&self, dir: &Path) -> Result<(), ShellError> {
        debug_assert!(!arke_core::fs::is_ui_thread());
        desktop::open_terminal(&real(dir)).map_err(terminal_error)
    }

    fn run_in(&self, command_line: &str, dir: &Path) -> Result<(), ShellError> {
        debug_assert!(!arke_core::fs::is_ui_thread());
        desktop::run_in(command_line, &real(dir)).map_err(ShellError::from)
    }

    fn run_program(&self, program: &Path, args: &std::ffi::OsStr) -> Result<(), ShellError> {
        debug_assert!(!arke_core::fs::is_ui_thread());
        // The arguments come as one command line, quoted as for a shell (`external.rs`): read
        // as a shell would, and started without one. A path among them is the file's own.
        let mut command = std::process::Command::new(&*real(program));
        command.args(
            desktop::split_words(args)
                .into_iter()
                .map(|word| arke_core::name::decode(&word.to_string_lossy()).into_owned()),
        );
        desktop::spawn_detached(&mut command).map_err(ShellError::from)
    }

    fn net_probe(&self) -> Option<std::sync::Arc<dyn arke_core::net::NetProbe>> {
        // No probing of servers, so no tracking of network folders either.
        None
    }

    fn set_autostart(&self, on: bool) -> Result<(), ShellError> {
        autostart::set(on).map_err(ShellError::from)
    }

    fn set_start_menu(&self, _on: bool) -> Result<(), ShellError> {
        Err(ShellError::NotOnThisSystem)
    }

    fn choose_app(
        &self,
        path: &Path,
        _owner: Option<crate::shell::WindowRef>,
    ) -> Result<(), ShellError> {
        choose_app(&real(path))
    }

    fn write_pipe(&self, _pipe: &str, _line: &str) -> Result<(), ShellError> {
        Err(ShellError::NotOnThisSystem)
    }

    fn render_pdf(
        &self,
        _path: &Path,
        _page: u32,
        _max: (u32, u32),
    ) -> Result<crate::shell::PdfRender, ShellError> {
        Err(ShellError::NotOnThisSystem)
    }
}

/// "Open with" for `path`: Arke's dialog over the applications the desktop has for the file's
/// type, with "always" for the choice (the user's `mimeapps.list`). The desktop's own chooser
/// (the portal's `OpenURI` with `ask`) is not used: on several compositors it is accepted and
/// never shown. Background thread: asks the user.
fn choose_app(path: &Path) -> Result<(), ShellError> {
    let is_dir = path.is_dir();
    // Hold the commands alongside the same catalog shown to the user until the dialog closes.
    let (choices, apps): (Vec<_>, Vec<_>) = menu::choose_with(path).into_iter().unzip();
    let name = path
        .file_name()
        .map_or_default(|n| n.to_string_lossy().into_owned());
    let kind = menu::kind_name(path);
    let answer =
        crate::shell_prompts::ask(crate::shell_prompts::Prompt::ChooseApp { name, apps, kind });
    match answer {
        crate::shell_prompts::Answer::Executable(program) => executable_picker::launch(&program, path)?,
        crate::shell_prompts::Answer::App(index, always) => {
            let app = choices.get(index).ok_or(ShellError::NoFileApp)?;
            let mut command = std::process::Command::new(&app.exe);
            command.args(&app.args);
            arke_platform::linux::desktop::spawn_detached(&mut command)?;
            if let (true, Some(id)) = (always, &app.id) {
                arke_platform::linux::desktop::set_default(&menu::mime_of(path), id, true)?;
            }
        }
        _ => return Ok(()),
    }
    if !is_dir {
        recent::record(path);
    }
    Ok(())
}

/// Time of day for today and yesterday, month and day in the same year, full date before.
fn short_time(at: SystemTime, now: SystemTime) -> String {
    let (Some(then), Some(today)) = (time::local_parts(at), time::local_parts(now)) else {
        return String::new();
    };
    let day = |date: [u16; 6]| {
        arke_core::time::days_from_civil(date[0].into(), date[1].into(), date[2].into())
    };
    let clock = format!("{:02}:{:02}", then[3], then[4]);
    let (month, day_of_month) = (then[1].to_string(), then[2].to_string());
    match day(today) - day(then) {
        0 => t!("time.today", time = clock).into_owned(),
        1 => t!("time.yesterday", time = clock).into_owned(),
        _ if then[0] == today[0] => {
            t!("time.this_year", month = month, day = day_of_month).into_owned()
        }
        _ => t!(
            "time.date",
            year = then[0],
            month = month,
            day = day_of_month
        )
        .into_owned(),
    }
}

/// `$NAME` and `${NAME}` in `input`, replaced from this process's environment. A variable that
/// isn't set stays as it was written, and so does a `$` that starts no variable.
fn expand_variables(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(dollar) = rest.find('$') {
        out.push_str(&rest[..dollar]);
        let after = &rest[dollar..];
        let (name, tail) = match after[1..].chars().next() {
            Some('{') => match after[2..].find('}') {
                Some(end) => (&after[2..2 + end], &after[3 + end..]),
                // Never closed: the rest as it is.
                None => break,
            },
            Some(first) if first.is_ascii_alphabetic() || first == '_' => {
                let end = after[1..]
                    .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
                    .map_or(after.len(), |at| 1 + at);
                (&after[1..end], &after[end..])
            }
            // A lone dollar, or one before a digit or a sign.
            _ => {
                out.push('$');
                rest = &after[1..];
                continue;
            }
        };
        match std::env::var(name) {
            Ok(value) => out.push_str(&value),
            // Not set: as it was written.
            Err(_) => out.push_str(&after[..after.len() - tail.len()]),
        }
        rest = tail;
    }
    out.push_str(rest);
    out
}

/// What the desktop says when a file can't be opened, as Arke shows it.
fn open_error(error: desktop::OpenError) -> ShellError {
    use desktop::OpenError as E;
    match &error {
        E::NoDefault { .. } | E::Missing { .. } => {
            log::info!("open: {error}");
            ShellError::NoDefaultApp
        }
        E::Spawn { app, .. } => {
            log::warn!("open: {error}");
            ShellError::OpenWith {
                app: app.clone(),
                error: error.to_string(),
            }
        }
        E::Terminal { app }
        | E::DbusOnly { app }
        | E::TakesNoFile { app }
        | E::NoCommand { app } => ShellError::OpenWith {
            app: app.clone(),
            error: error.to_string(),
        },
        E::Portal(reason) => ShellError::Io(std::io::Error::other(reason.clone())),
    }
}

/// [`open_error`] of a terminal.
fn terminal_error(error: desktop::TerminalError) -> ShellError {
    match error {
        desktop::TerminalError::None => {
            log::info!("open in terminal: {error}");
            ShellError::OpenWith {
                app: t!("error.terminal").into_owned(),
                error: error.to_string(),
            }
        }
        desktop::TerminalError::Spawn { program, source } => {
            log::warn!("open in terminal, {program}: {source}");
            ShellError::OpenWith {
                app: program,
                error: source.to_string(),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn an_internal_drag_moves_only_within_one_known_mount() {
        let mounts = [
            (PathBuf::from("/mnt/disk/usb"), MountKind::Local),
            (PathBuf::from("/mnt/disk"), MountKind::Local),
        ];
        let same = [PathBuf::from("/mnt/disk/a"), PathBuf::from("/mnt/disk/b")];
        assert!(same_mount(&mounts, &same, Path::new("/mnt/disk/sub")));
        assert!(!same_mount(&mounts, &same, Path::new("/mnt/disk/usb")));
        assert!(!same_mount(
            &mounts,
            &[same[0].clone(), "/mnt/disk/usb/a".into()],
            Path::new("/mnt/disk")
        ));
        assert!(!same_mount(
            &mounts,
            &["/other/a".into()],
            Path::new("/other/b")
        ));
    }

    #[test]
    fn previews_use_the_deepest_mount_without_reading_discs_or_unknown_paths() {
        let mounts = [
            ("/mnt/share/dvd".into(), MountKind::Optical),
            ("/mnt/share".into(), MountKind::Remote),
            ("/mnt".into(), MountKind::Local),
        ];
        assert_eq!(media_local(&mounts, Path::new("/mnt/photo")), Some(true));
        assert_eq!(
            media_local(&mounts, Path::new("/mnt/share/photo")),
            Some(false)
        );
        assert_eq!(
            media_local(&mounts, Path::new("/mnt/share/dvd/photo")),
            None
        );
        assert_eq!(media_local(&mounts, Path::new("/unknown")), None);
    }

    /// Today shows the time of day, yesterday too (and says so), a date in another year the
    /// date; whatever the zone, as both times are in the same one.
    #[test]
    fn times_are_formatted_like_the_windows_shell() {
        let now = SystemTime::now();
        let hour = format!("{:02}:", time::local_parts(now).unwrap()[3]);
        let today = short_time(now, now);
        assert!(today.contains(&hour), "{today}");
        let yesterday = short_time(now - Duration::from_hours(24), now);
        assert!(yesterday.contains(':') && yesterday != today, "{yesterday}");
        let long_ago = short_time(SystemTime::UNIX_EPOCH + Duration::from_hours(24), now);
        assert!(
            long_ago.chars().any(|c| c.is_ascii_digit()) && !long_ago.contains(':'),
            "{long_ago}"
        );
        assert_eq!(
            short_time(SystemTime::UNIX_EPOCH - Duration::from_secs(1), now),
            ""
        );
        let full = LinuxShell.format_time(now);
        assert_eq!(full.len(), 16, "{full}");
        assert_eq!(
            LinuxShell.format_time(SystemTime::UNIX_EPOCH - Duration::from_secs(1)),
            ""
        );
    }

    #[test]
    fn variables_and_the_home_folder_are_expanded() {
        let home = std::env::var("HOME").unwrap();
        let shell = LinuxShell;
        assert_eq!(shell.expand_env("~"), home);
        assert_eq!(shell.expand_env("  ~/docs "), format!("{home}/docs"));
        assert_eq!(shell.expand_env("$HOME/x"), format!("{home}/x"));
        assert_eq!(shell.expand_env("${HOME}"), home);
        assert_eq!(
            shell.expand_env("$ARKE_NO_SUCH_VARIABLE/x"),
            "$ARKE_NO_SUCH_VARIABLE/x"
        );
        assert_eq!(
            shell.expand_env("${ARKE_NO_SUCH_VARIABLE}"),
            "${ARKE_NO_SUCH_VARIABLE}"
        );
        assert_eq!(shell.expand_env("a$ b"), "a$ b");
        assert_eq!(shell.expand_env("100$"), "100$");
        assert_eq!(shell.expand_env("${unclosed"), "${unclosed");
        assert_eq!(shell.expand_env("$1x"), "$1x");
        assert_eq!(shell.expand_env("plain/path"), "plain/path");
        let path = shell.expand_env("$PATH");
        assert!(path.contains(':'), "PATH has several folders: {path}");
    }

    /// What a listing makes of names that are no UTF-8, end to end up to what the open
    /// operation is given: the path of each listed item leads back to its own file, by the
    /// file's own name, whichever of two that read the same was chosen.
    #[test]
    fn listed_names_lead_to_the_file_that_was_chosen() {
        use arke_core::fs::Fs as _;
        use std::os::unix::ffi::{OsStrExt as _, OsStringExt as _};
        if !pipe::private_session(
            module_path!(),
            "listed_names_lead_to_the_file_that_was_chosen",
        ) {
            return;
        }
        // Always resolve a real Exec template, independent of the user's associations, terminal
        // emulator or installed desktop. Construct the command but never start it.
        let profile = PathBuf::from(std::env::var_os("XDG_DATA_HOME").unwrap());
        let apps = profile.join("applications");
        std::fs::create_dir(&apps).unwrap();
        std::fs::write(
            profile.join("mimeapps.list"),
            "[Default Applications]\ntext/plain=fixture.desktop;\n",
        )
        .unwrap();
        std::fs::write(
            apps.join("fixture.desktop"),
            "[Desktop Entry]\nType=Application\nName=Fixture\nExec=fixture %f\n",
        )
        .unwrap();
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        let files: Vec<(std::ffi::OsString, &[u8])> = vec![
            (std::ffi::OsString::from("Report.txt"), b"upper"),
            (std::ffi::OsString::from("report.txt"), b"lower"),
            (std::ffi::OsString::from(r"a\b.txt"), b"backslash"),
            (
                std::ffi::OsString::from_vec(vec![
                    0xFF, 0xFE, b'-', b'r', b'a', b'w', b'.', b't', b'x', b't',
                ]),
                b"one",
            ),
            (
                std::ffi::OsString::from_vec(vec![
                    0xFE, 0xFF, b'-', b'r', b'a', b'w', b'.', b't', b'x', b't',
                ]),
                b"two",
            ),
        ];
        for (name, content) in &files {
            std::fs::write(dir.join(name), content).unwrap();
        }
        // The listing the explorer shows, and the path it makes of each name.
        let listed: Vec<arke_core::Entry> = arke_core::RealFs
            .read_dir(dir)
            .unwrap()
            .map(Result::unwrap)
            .collect();
        assert_eq!(listed.len(), files.len());
        for entry in &listed {
            let chosen = dir.join(&*entry.name);
            // The file the path leads to, read through the file system layer: the one whose
            // name on disk is what the listed name decodes to, with its own content.
            let content = arke_core::RealFs.read(&chosen, 99).unwrap();
            let decoded: std::ffi::OsString = arke_core::name::decode(&entry.name).into_owned();
            let (name, expected) = files.iter().find(|(name, _)| *name == decoded).unwrap();
            assert_eq!(content, *expected);
            // What the open operation is given: that file's own path, and nothing else.
            let own = dir.join(name);
            let (application, targets, is_dir) = opening(&chosen).unwrap();
            assert!(!is_dir);
            assert_eq!(targets, [desktop::Target::File(own.clone())]);
            let command = application.command(&targets).unwrap();
            let mut args = command.get_args();
            assert_eq!(args.next().unwrap().as_bytes(), own.as_os_str().as_bytes());
            assert!(args.next().is_none());
        }
    }

    /// Missing local items do not acquire actions or fabricated metadata.
    #[test]
    fn missing_paths_have_no_shell_actions_or_properties() {
        if !pipe::private_session(
            module_path!(),
            "missing_paths_have_no_shell_actions_or_properties",
        ) {
            return;
        }
        let shell = LinuxShell;
        let fixture = tempfile::tempdir().unwrap();
        let absent = fixture.path().join("absent");
        let nowhere = absent.as_path();
        // A folder that isn't there can't get a new folder; the reason is the user's.
        assert!(matches!(
            shell.file_op(
                &FileOp::NewFolder {
                    parent: nowhere.to_path_buf(),
                    name: "x".into()
                },
                None
            ),
            Err(ShellError::Io(_))
        ));
        // Nothing offers anything for a file that isn't there: an empty menu, not an error.
        let read = shell
            .shell_menu(&[nowhere.to_path_buf()], false, false)
            .unwrap();
        assert!(read.entries.is_empty(), "{:?}", read.entries);
        shell.release_shell_menu(read.session);
        assert!(shell.run_in("", nowhere).is_err());
        assert_eq!(shell.file_details(nowhere), FileDetails::default());
        // The root file system is a volume, with its kind, a name and its block size.
        let root = shell.volume_info(Path::new("/")).unwrap();
        assert!(!root.file_system.is_empty() && !root.label.is_empty());
        assert!(root.cluster >= 512, "{root:?}");
        assert!(shell.volume_info(Path::new("/")).is_some());
    }
}
