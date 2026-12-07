# Arch Linux

Two AUR packages, alternatives to each other; install one:

- `arke` (`PKGBUILD`) builds from source with Arch's `rust` and `cargo` packages.
- `arke-bin` (`PKGBUILD.bin`) repackages the tarball of a fork release, built on Ubuntu 22.04,
  so it runs with glibc 2.35 and later.

Upstream Koimsurai/Arke ships Windows only, so both follow the Linux releases of
<https://github.com/abelxiaoxing/Arke>: one `linux-<version>-<build>` tag each. Both recipes pin
that tag's commit (`_commit`; `PKGBUILD.bin` also `_tag` and the tarball's digest), and both
require `plocate`.

## New release

In both recipes set `pkgver` and `_commit` (in `PKGBUILD.bin` also `_tag` and the digest from
the release's `SHA256SUMS`), and reset `pkgrel` to 1. Then, in each AUR checkout
(`ssh://aur@aur.archlinux.org/arke.git`, `.../arke-bin.git`):

```bash
cp <Arke checkout>/installer/arch/PKGBUILD .   # PKGBUILD.bin for arke-bin
makepkg --printsrcinfo > .SRCINFO
namcap PKGBUILD && makepkg -si                  # the build is the test
git commit -am 'upstream release' && git push
```

## Build a recipe here

On Arch with `base-devel`, in this directory:

```bash
makepkg -s                     # arke
makepkg -p PKGBUILD.bin -s     # arke-bin
```

Install one resulting `.pkg.tar.zst` with `pacman -U`. Each fork release also carries prebuilt
`arke` and `arke-bin` Arch packages for `pacman -U` without the AUR.
