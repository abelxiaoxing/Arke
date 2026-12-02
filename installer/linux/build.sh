#!/bin/bash
# Builds Arke for Linux and packages it as a tar.gz: `dist/arke-<version>-<commit>-linux-x86_64/`
# beside `dist/arke-<version>-<commit>-linux-x86_64.tar.gz` and its `.sha256`.
#
#   installer/linux/build.sh            in Docker, on the Ubuntu 22.04 baseline (the default)
#   installer/linux/build.sh --local    on this machine, with whatever it has
#
# One binary, both display servers (GPUI's Wayland and X11 backends): no `target-cpu=native`,
# the plain x86-64 instruction set, so the tar.gz runs on any x86-64 desktop whose glibc is at
# least the one it was built with (printed at the end). Inside Docker that is glibc 2.35
# (Ubuntu 22.04); built with `--local`, whatever the machine has.
#
# Needs: Docker (unless `--local`), `binutils` (`ldd`, `objdump`), `tar`, `sha256sum`. Then
# `installer/linux/package.sh` makes the .deb and the AppImage of the same staging where
# `dpkg-deb` and `mksquashfs` are (the Dockerfile has both).
set -euo pipefail

cd "$(dirname "$0")/../.."
local_build=0
for arg in "$@"; do
    case "$arg" in
        --local) local_build=1 ;;
        *) echo "usage: installer/linux/build.sh [--local]" >&2; exit 2 ;;
    esac
done

# A linked worktree's .git file points outside the Docker bind mount. Resolve the revision
# where the checkout lives, then use the same revision and timestamp for every artifact.
export ARKE_COMMIT=${ARKE_COMMIT:-$(git -c safe.directory="$PWD" rev-parse --short=8 HEAD)}
export SOURCE_DATE_EPOCH=${SOURCE_DATE_EPOCH:-$(git -c safe.directory="$PWD" log -1 --format=%ct HEAD)}
[[ -n $ARKE_COMMIT && -n $SOURCE_DATE_EPOCH ]] || { echo 'build from a Git checkout with a known revision and timestamp' >&2; exit 1; }

if [ "$local_build" = 0 ]; then
    image=arke-linux-build
    docker build -q -t "$image" -f installer/linux/Dockerfile installer/linux >/dev/null
    exec docker run --rm -v "$PWD:/src" -v arke-linux-target:/target -w /src \
        -e ARKE_COMMIT -e SOURCE_DATE_EPOCH "$image" \
        bash installer/linux/build.sh --local
fi

version=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)
name="arke-$version-$ARKE_COMMIT-linux-x86_64"
target=x86_64-unknown-linux-gnu

# The build info `crates/app/build.rs` embeds: a development build of this commit. No update
# checks (`ARKE_RELEASES_REPO` stays empty): the Windows updater has no Linux counterpart yet.
export CARGO_TARGET_DIR=${CARGO_TARGET_DIR:-/target}
export CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_RUSTFLAGS="-C target-cpu=x86-64"
export ARKE_VERSION="$version" ARKE_CHANNEL=dev
echo "building $name"
# The AppImage's per-user mount is not executable by root. Embed a headless helper from
# the same checkout; tar and deb keep using their installed binary without extracting it.
cargo build --locked --release --target "$target" -p arke-platform --features portable-helper --bin arke-file-helper
export ARKE_FILE_HELPER
ARKE_FILE_HELPER=$(realpath "$CARGO_TARGET_DIR/$target/release/arke-file-helper")
cargo build --locked --release -p arke-app --bin arke --target "$target"
exe="$CARGO_TARGET_DIR/$target/release/arke"

dist=dist
staging="$dist/$name"
rm -rf "$staging"
mkdir -p "$staging/bin" "$staging/share/applications" \
    "$staging/share/icons/hicolor/32x32/apps" "$staging/share/icons/hicolor/96x96/apps"
cp "$exe" "$staging/bin/arke"
cp LICENSE THIRD_PARTY_{LICENSES,NOTICES}.md installer/linux/README.md "$staging/"
cp crates/app/assets/brand/arke-32.png "$staging/share/icons/hicolor/32x32/apps/arke.png"
cp crates/app/assets/brand/arke-96.png "$staging/share/icons/hicolor/96x96/apps/arke.png"
cp installer/linux/arke.desktop "$staging/share/applications/"

# The same bytes whoever builds: sorted, with no names or times of the builder's.
tar --sort=name --owner=0 --group=0 --numeric-owner --mtime="@$SOURCE_DATE_EPOCH" \
    -czf "$dist/$name.tar.gz" -C "$dist" "$name"
(cd "$dist" && sha256sum "$name.tar.gz" > "$name.tar.gz.sha256")

echo
echo "binary:   $staging/bin/arke ($(du -h "$staging/bin/arke" | cut -f1))"
echo "tar.gz:   $dist/$name.tar.gz ($(du -h "$dist/$name.tar.gz" | cut -f1))"
echo "SHA-256:  $(cut -d' ' -f1 "$dist/$name.tar.gz.sha256")"
echo "glibc:    $(objdump -T "$exe" | sed -n 's/.*GLIBC_\([0-9.]*\).*/\1/p' | sort -uV | tail -1) at most"
echo "libstdc++: $(objdump -T "$exe" | sed -n 's/.*GLIBCXX_\([0-9.]*\).*/\1/p' | sort -uV | tail -1) at most"
echo "needs:    $(ldd "$exe" | awk '{print $1}' | grep '^lib' | sort | tr '\n' ' ')"

# The Debian package and the AppImage from the same staging, where the tools are.
bash installer/linux/package.sh
