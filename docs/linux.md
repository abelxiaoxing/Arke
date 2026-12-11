# Linux

Arke uses one binary for Wayland and X11. Run `arke <folder>` in a graphical session;
the first window logs the backend it actually connected to. To select X11 in a Wayland
session with Xwayland, run `env -u WAYLAND_DISPLAY arke <folder>`. Without a display,
a normal launch exits with a diagnostic.

## Build, run and package

From a checkout containing the Linux port, with rustup and a C toolchain installed:

```sh
# Ubuntu/Debian build libraries, graphics driver and the whole-computer search provider
sudo apt-get install build-essential pkg-config libxkbcommon-dev libxkbcommon-x11-dev \
    libwayland-dev libfontconfig1-dev libfreetype6-dev libx11-xcb-dev libxext-dev \
    libx11-dev libgl1-mesa-dev libegl-mesa0 libvulkan-dev mesa-vulkan-drivers plocate
rustup toolchain install 1.100.0 --profile minimal --component rustfmt,clippy
cargo +1.100.0 build --locked -p arke-app --bin arke
./target/debug/arke "$HOME"
installer/linux/build.sh                 # Docker: Ubuntu 22.04, x86-64, glibc 2.35
```

Build `arke-app`, not the workspace's default members: `arke-indexd` is an NTFS service,
not a Linux component. Whole-computer search uses the distribution's **plocate** database;
enable its update job or run `sudo updatedb` for the first search. Arke does not install an
indexer. Settings are in `$XDG_CONFIG_HOME/arke/settings.json`, logs in
`$XDG_STATE_HOME/arke/arke.log`, rebuildable data in `$XDG_CACHE_HOME/arke` (defaults:
`~/.config`, `~/.local/state`, `~/.cache`).

`installer/linux/build.sh` stages `dist/arke-<version>-<commit>-linux-x86_64/` and makes
the tar.gz, `.deb` and AppImage plus a SHA-256 file for each. Use `sha256sum -c` in `dist/`;
the tarball runs unpacked, the `.deb` installs `/usr/bin/arke`, and the AppImage runs directly
(or with `--appimage-extract-and-run` without FUSE). All need a desktop GPU driver and fonts;
see the [packaged README](../installer/linux/README.md) for runtime libraries. To build using
local libraries instead of the baseline, set `CARGO_TARGET_DIR="$PWD/target"` and run
`installer/linux/build.sh --local`. The result then requires the builder's library versions.
[Arch recipes](../installer/arch/README.md) build `arke` from source and repackage the tarball as
`arke-bin`, the AUR packages, each pinned to the commit of a release tag.

## Everyday use

- **Navigation and files.** Ctrl+L focuses the address bar (including Fcitx5 preedit and
  commit), Alt+Left/Right navigates history, Ctrl+T opens a tab, Ctrl+H shows dotfiles,
  F2 renames and Delete uses the freedesktop Trash. Names are case-sensitive; even filenames
  that are not UTF-8 keep their bytes. Locations includes mounted disks and GVfs/KIO shares.
  Pins and desktop bookmarks, the interface font and the Linux setup preset follow desktop
  conventions. There is no second key scheme.
  [See Chinese input in the address bar on Wayland.](../.github/assets/linux-fcitx5.png)
- **SFTP.** Enter `sftp://user@host:2222/folder` in the address bar. If authentication is
  needed, Arke opens the sign-in dialog for that folder. Check the SSH fingerprint before
  trusting a new or changed host key. Passwords and key passphrases stay in memory unless you
  select **Save credentials in the desktop keyring**. This uses the desktop's Secret Service
  (for example GNOME Keyring), scoped to the server, port and account. If the keyring cannot
  save the credentials, the connection still opens for this session. To remove an entry, use
  the desktop keyring manager or remove the last saved location for that account from Arke.
- **Copy, move and delete.** The Linux engine uses the shared conflict review: directories
  merge, while colliding files can be kept under a new name, replaced or skipped. A file
  that changes after review is not silently replaced. Undo removes new copies, not files
  that already existed in a merged directory. If a mount has no Trash, deletion there is
  permanent and requires confirmation. The desktop notification service, if present, receives
  completion/failure notices independently of the operation's result.
- **Clipboard and drag.** Ctrl+C/X/V exchanges local files as `text/uri-list` and
  `x-special/gnome-copied-files`. An X11 window owns an X selection; a Wayland window uses
  its focused `wl_seat` and a real input serial, without a second connection, `wl-copy` or an
  X server. Paste checks the current offer; finishing a cut must not clear a later selection.
  Drag local files from a row, tile or shelf to another application, or drop files into Arke.
  Across applications Arke offers/accepts a **copy**. Use cut and paste to explicitly move.
  In-window list drags keep the usual same-mount move / cross-mount copy and modifier keys.
- **Properties.** Alt+Enter shows the item's owner and group (IDs even when no account name
  is available), permissions in symbolic and octal notation, MIME type and a link's stored
  target, including a dangling link. The **Permissions** column can be shown and sorted in
  Details; neither drawing it nor sorting it looks up accounts.
  [See files sorted by their Unix permissions.](../.github/assets/linux-permissions.png)
- **New, icons and Home.** Put regular files in the XDG Templates directory (normally
  `~/Templates`); choose one from the background **New** menu to create a copy. Arke's own
  icons remain the default. Enable **Use the desktop theme for file and folder icons** to use
  installed theme artwork (SVG or raster) with a bundled fallback. Home reads local recent
  files from `recently-used.xbel`; successful opens are recorded unless GNOME or GTK privacy
  settings disable recent files. Remote history entries are not opened or probed.
- **Opening.** Markdown can use a plain-text editor when it has no dedicated handler. If no
  default is available, opening a file offers an application chooser. Search by name, desktop
  ID or executable even when other applications are collapsed. Enter opens the first match
  once; check **Always use** to change the default for this file type only. **Choose an
  executable** opens the file once without changing defaults. **More options** lists desktop actions that take the selected item
  and do something other than open it normally, plus installed Dolphin service menus and
  Nautilus scripts. If none apply, **More options** is omitted. Ordinary application
  launchers stay under **Open with**. **Show in the file manager** explicitly asks the
  desktop to reveal the item (`org.freedesktop.FileManager1.ShowItems`).
  The **Open folders in Arke** switch changes the user's MIME defaults, retaining alternatives.
- **Terminal.** Open in Terminal starts in the chosen folder. It honors `$TERMINAL` first,
  then tries desktop terminal launchers and installed terminal emulators on `PATH`.

## Session integration

`arke --resident [folder]` claims `org.arke.Arke` on the session bus. A normal subsequent
launch hands its request to that process. Plain `arke` does **not** create a resident;
`--no-resident` bypasses handoff, `--new-window` requests a separate window and `--quit`
stops the resident. With the tray enabled, a registered StatusNotifierItem host can show
the icon and its DBusMenu. Only then can the keep-running setting leave Arke windowless.
Closing the last window without a host quits (including GNOME without a tray extension).
Losing the last host also releases a windowless resident.

**Start when I sign in** manages `$XDG_CONFIG_HOME/autostart/arke.desktop`, which launches
`--background`. It doesn't replace unrelated entries or store an AppImage's temporary mount
path. Login startup waits briefly for a panel; it doesn't keep an invisible process if none
appears.

In resident mode enable **Open Arke with a desktop shortcut** to request the desktop's
`GlobalShortcuts` portal. Super+E is a preference, not a key grab; Settings reports the
actual grant or refusal. If Hyprland lists an action ending in `:open` in
`hyprctl globalshortcuts`, use that exact ID: `hl.bind("SUPER + E", hl.dsp.global("<listed-id>"))`
in a Lua config, or `bind = SUPER, E, global, <listed-id>` in a classic config. Without a
shortcut portal use `hl.bind("SUPER + E", hl.dsp.exec_cmd("arke"))` or `bind = SUPER, E, exec, arke`.
GNOME/KDE can likewise assign a custom shortcut running `arke`. Arke never edits these bindings.

## Review map and limits

- `crates/platform/src/linux/`: XDG applications, mounts, Trash, copy/move engine, X11
  clipboard, metadata, recent documents, notifications. `crates/app/src/platform/linux/`
  adapts these to the shell, D-Bus instance protocol, SNI/DBusMenu, shortcuts and autostart.
  `crates/core/src/name.rs` encodes non-UTF-8 bytes losslessly in Arke's display strings;
  Linux system calls and file URLs use the decoded bytes.
- **Elevation** (`linux/elevate.rs` in both crates): retry the items that failed for lack of
  access, not the entire GUI. A private mode-0600 plan describes operations and paths.
  `pkexec` authenticates a system installation; when it cannot, Arke prompts for the user's
  sudo password and feeds `/usr/bin/sudo -S` via stdin. Portable builds also prompt. Root cannot
  enter a per-user FUSE mount, so the AppImage writes its embedded headless file helper into the
  operation's private directory and removes it afterwards. No executable is chosen from `PATH`
  or `APPIMAGE`. Cancellation is not success; the password never enters the plan or command line.
- **GPUI patches:** [third_party/README.md](../third_party/README.md) lists the X11 XIM focus
  fix, XDND and Wayland file offers. Xwayland's clipboard bridge remains the compositor's
  responsibility when programs actually use different backends; native Wayland does not
  depend on that bridge.
- File type detection uses MIME filename globs, not content sniffing. Properties can display
  media details using an optional `ffprobe`. Enter opens a video in the desktop player;
  the Windows Media Foundation player in Quick Look is not a Linux decoder.
  System PDF/video thumbnails, unmount/eject, the Windows updater and Flatpak are not part of
  this port. The Wayland compositor, not Arke, chooses absolute screen coordinates.

## Verification

`linux-app` in [CI](../.github/workflows/ci.yml) lists the Linux crate set, compiler flags and
smoke dependencies. Use the `linux` nextest profile; its exclusions are Windows path and shell
fixtures, not substitutes for testing the Windows build. Run with `LC_ALL=C.UTF-8` for the
sorting fixtures.

```sh
cargo fmt --all --check && typos && cargo shear
cargo clippy --locked -p arke-core -p arke-formats -p arke-notes -p arke-remote \
    -p arke-platform -p arke-ui -p arke-app -p xtask -p genfiles -p genicon --features arke-platform/portable-helper --all-targets -- -D warnings
LC_ALL=C.UTF-8 cargo nextest run --locked --profile linux -p arke-core -p arke-formats \
    -p arke-notes -p arke-remote -p arke-platform -p arke-ui -p arke-app
cargo test --locked -p arke-platform private_database_searches -- --ignored
xvfb-run -a cargo nextest run --locked -p arke-platform --profile linux --run-ignored only \
    -E 'test(/linux::clipboard::live_tests/)'
xvfb-run -a sh -c 'ARKE_XDND_TEST_DISPLAY="$DISPLAY" cargo test --locked -p gpui-pre-linux --lib external_client_xdnd -- --ignored'
```

- `tools/linux-smoke.sh <arke> <existing-folder>` checks the actual backend, first frame and
  folder listing. `ARKE_SMOKE_IME=1` also types `baogao`, commits 报告 and verifies navigation.
  CI runs this on native X11 (Xvfb) and native Wayland (headless sway).
- `python3 tools/linux-drag-check.py {x11,wayland} <arke> <new-evidence-dir>` drives a real
  Arke and GTK3 peer on a private display and bus. Run once per backend; `--baseline` expects
  the pre-export build to fail to offer a drag. Compare the received URI bytes and copied file,
  a cancelled drag followed by a successful one, and the reverse direction. A screenshot of a
  drag cursor is not evidence of delivery.
- `tools/linux-desktop-check.sh <arke> [screenshot-directory]` drives the Arke it launched in
  an unlocked Hyprland session, using temporary XDG directories, then returns focus to the
  terminal and restores Chinese input. Inspect the properties, menu and chooser screenshots.
  `ARKE_CHECK_IME=1` checks Chinese commit and navigation; `ARKE_CHECK_ELEVATE=1` also
  replaces the clipboard to test a copy into a read-only directory.
  Authenticate only in the dialog, not in the script. Real GNOME, Plasma and Xorg sessions and
  a native Windows CI run are separate checks, not implied by Xvfb/sway or an MSVC cross-check.
