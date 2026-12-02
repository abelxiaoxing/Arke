# Arch Linux

`PKGBUILD` builds `arke` from source; `PKGBUILD.bin` packages the Ubuntu 22.04 tarball as
`arke-bin`. They are alternatives, not packages to install together. Both require `plocate`.
Run `makepkg` as an ordinary user on Arch with `base-devel` installed.

The Linux integration candidate is based on upstream 0.11.0. Its public release tag does not
contain this port, and these recipes do not assume a published Linux tarball. Use a fresh build
directory per recipe. Neither recipe changes any tags or publishes anything:

```bash
# Run from the integration worktree. The common Git directory also works for linked worktrees.
repo=$(git rev-parse --path-format=absolute --git-common-dir)
commit=$(git rev-parse HEAD)
short=$(git rev-parse --short=8 "$commit")
dir=$(mktemp -d)
mkdir "$dir/source" "$dir/binary"
cp installer/arch/PKGBUILD "$dir/source/PKGBUILD"
(cd "$dir/source" && ARKE_SOURCE_URL="file://$repo" ARKE_SOURCE_COMMIT="$commit" makepkg -s)

archive="arke-0.11.0-$short-linux-x86_64.tar.gz"
cp installer/arch/PKGBUILD.bin "$dir/binary/PKGBUILD"
cp "dist/$archive" "$dir/binary/"
# Obtain the expected digest from the trusted builder, independently of the archive.
digest=$(cut -d' ' -f1 "dist/$archive.sha256")
(cd "$dir/binary" && ARKE_BIN_ARCHIVE="$archive" ARKE_BIN_SHA256="$digest" makepkg -s)
```

`arke-bin` refuses missing inputs, other package versions, and checksum mismatches. A verified
0.10.3 archive is not a 0.11.0 input. For a future published Linux release, pin its own source
revision and archive digest before submitting either recipe to the AUR. Install one resulting
`.pkg.tar.zst` with `pacman -U`.
