# Arke for Linux (x86-64)

One `arke` binary with both display backends: it connects to the Wayland compositor the session
runs (`WAYLAND_DISPLAY`), else to the X server (`DISPLAY`), and says which in its log
(`display backend: Wayland` or `display backend: X11`).

Copy, move, rename and trash files from the file list. Use **Open with** to choose a
desktop application and **More options** for desktop actions. Whole-computer search
requires `plocate` and its database. Install `plocate` through your distribution and
run its `updatedb` job before the first search.

## Run it

```
tar xzf arke-<version>-<commit>-linux-x86_64.tar.gz
arke-<version>-<commit>-linux-x86_64/bin/arke <folder>
```

No installation is needed. For the application menu, copy `share/applications/arke.desktop` to
`~/.local/share/applications/` and the `share/icons/hicolor/*/apps/arke.png` files beside their
kind under `~/.local/share/icons/hicolor/`, put `bin` on the `PATH` (the desktop file runs
`arke`), and run `update-desktop-database ~/.local/share/applications` for the folder type.

Arke keeps its files under the XDG base directories: settings under
`~/.config/arke/settings.json`, the log under `~/.local/state/arke/arke.log`, and thumbnails
under `~/.cache/arke/`. The whole-computer search database belongs to `plocate`.

## What it needs

- glibc 2.35 or newer (the binary was built on Ubuntu 22.04; its newest symbol is from 2.35):
  Ubuntu 22.04 and later, Debian 12 and later, Fedora 37 and later, Arch, openSUSE Leap 16 and
  Tumbleweed. Not Ubuntu 20.04 or Debian 11.
- Libraries: `libxkbcommon`, `libxkbcommon-x11`, `libxcb`, `libbsd` (every desktop has them);
  loaded when in use, so not listed by `ldd`: `libwayland-client` (Wayland), `libvulkan` with a
  Vulkan driver (`mesa-vulkan-drivers`, or the proprietary driver's) or, failing that, EGL with
  a GL driver, and `libxkbcommon-x11` and `libxcb` again for X11.
- TrueType fonts on the system, and one with the glyphs of your language for Chinese, Japanese
  or Korean names (`fonts-noto-cjk`).
- For input of Chinese, Japanese and the like: Fcitx5 with its Wayland input-method module
  (`fcitx5-module-wayland` on Debian and Ubuntu, part of `fcitx5-im` on Arch) in a Wayland
  session, its XIM module (`fcitx5-module-xorg`, `fcitx5-im`) in an X11 session.
- Optional: `ffprobe` (from FFmpeg) for audio and video metadata in Properties. Opening a
  media file uses your desktop player and does not require it.
- Optional: a desktop Secret Service (such as GNOME Keyring) to save SFTP passwords or key
  passphrases across restarts. Without one, signing in still works for the current session.
- Wayland sessions: a compositor with `xdg-shell` and `text-input-v3` (GNOME, KDE Plasma,
  Hyprland, Sway and others are fine). The first window's position is the compositor's.
- X11 sessions: any X server, including Xwayland (`WAYLAND_DISPLAY` unset).

`LICENSE`, `THIRD_PARTY_LICENSES.md` and `THIRD_PARTY_NOTICES.md` accompany the program.
The folder name identifies the source Git commit; see `docs/linux.md` in that checkout.

## Desktop integration and limits

- Files are opened with the application the desktop has for their type (`mimeapps.list`, as
  `xdg-open` does): by the file name's extension. A file whose type is only in its contents
  (no extension) has no application: Arke says so.
- A maximized window is restored by the window manager's own shortcut, not by its title bar
  button (GPUI exposes maximize only on Wayland).
- Use native file copy/paste or drag local files between Arke and other applications. Arke's
  own icons are the default; the desktop icon theme is optional. Alt+Enter shows permissions,
  owner, group, link target and MIME type. The New menu includes your XDG Templates files.
- Run `arke --resident` for the tray and global shortcut. A normal launch reuses a resident
  if present but does not create one. Without a tray host, closing the last window exits.
  Start at sign-in is opt-in. Desktop notifications, recent files and shortcuts depend on
  the corresponding desktop services and privacy settings. See `docs/linux.md` in the source.
