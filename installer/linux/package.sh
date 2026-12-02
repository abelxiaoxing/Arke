#!/bin/bash
# Packages what installer/linux/build.sh staged (`dist/arke-<version>-<commit>-linux-x86_64/`)
# as a Debian package and as an AppImage, beside the tar.gz. Run in the build container after
# build.sh, or on a machine with `dpkg-deb`, `mksquashfs` and `appimagetool` (downloaded when
# absent, through the proxy of the environment if any).
#
#   installer/linux/package.sh
#
# appimagetool is kept beside the build (CARGO_TARGET_DIR, else ~/.cache), downloaded once.
# The AppImage bundles the X11 client libraries Arke needs (libxkbcommon, libxcb, libbsd, libmd,
# libXau, libXdmcp) from the build machine (glibc 2.35 baseline); glibc, the Vulkan loader,
# fontconfig and the fonts stay the desktop's.
set -euo pipefail
cd "$(dirname "$0")/../.."
epoch=${SOURCE_DATE_EPOCH:-$(git -c safe.directory="$PWD" log -1 --format=%ct HEAD)}
version=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)
commit=${ARKE_COMMIT:-$(git -c safe.directory="$PWD" rev-parse --short=8 HEAD)}
name="arke-$version-$commit-linux-x86_64"
staging="dist/$name"
[ -d "$staging" ] || { echo "no $staging: run installer/linux/build.sh first" >&2; exit 1; }
date=$(date -u -d "@$epoch" +%Y-%m-%d 2>/dev/null || echo 1970-01-01)
export SOURCE_DATE_EPOCH=$epoch

# ─── Debian ───
if command -v dpkg-deb >/dev/null; then
    deb_tree="dist/deb/arke"
    rm -rf dist/deb && mkdir -p "$deb_tree/DEBIAN" "$deb_tree/usr/bin" "$deb_tree/usr/share/applications" \
        "$deb_tree/usr/share/icons/hicolor/scalable/apps" "$deb_tree/usr/share/icons/hicolor/32x32/apps" \
        "$deb_tree/usr/share/icons/hicolor/96x96/apps" "$deb_tree/usr/share/metainfo" "$deb_tree/usr/share/doc/arke"
    cp "$staging/bin/arke" "$deb_tree/usr/bin/arke"
    cp installer/linux/arke.desktop "$deb_tree/usr/share/applications/"
    cp installer/linux/arke.appdata.xml "$deb_tree/usr/share/metainfo/arke.appdata.xml"
    sed -i "s/@@VERSION@@/$version/; s/@@DATE@@/$date/" "$deb_tree/usr/share/metainfo/arke.appdata.xml"
    cp crates/app/assets/brand/arke-32.png "$deb_tree/usr/share/icons/hicolor/32x32/apps/arke.png"
    cp crates/app/assets/brand/arke-96.png "$deb_tree/usr/share/icons/hicolor/96x96/apps/arke.png"
    cp crates/app/assets/brand/arke.svg "$deb_tree/usr/share/icons/hicolor/scalable/apps/arke.svg"
    cp LICENSE "$deb_tree/usr/share/doc/arke/copyright"
    cp THIRD_PARTY_{LICENSES,NOTICES}.md "$deb_tree/usr/share/doc/arke/"
    cp installer/linux/README.md "$deb_tree/usr/share/doc/arke/README.md"
    size=$(du -sk --apparent-size "$deb_tree" | cut -f1)
    sed "s/@@VERSION@@/$version-$commit/; s/@@SIZE@@/$size/" installer/linux/deb/control.in > "$deb_tree/DEBIAN/control"
    deb="dist/arke_$version-${commit}_amd64.deb"
    # The same bytes whoever builds: root's ownership, the commit's time (SOURCE_DATE_EPOCH, and
    # the files' own mtimes, for dpkg-deb before it read the variable).
    find "$deb_tree" -exec touch -h -d "@$epoch" {} +
    dpkg-deb --root-owner-group -Zxz -b "$deb_tree" "$deb" >/dev/null
    (cd dist && sha256sum "$(basename "$deb")" > "$(basename "$deb").sha256")
    rm -rf dist/deb
    echo "deb:      $deb ($(du -h "$deb" | cut -f1))"
    echo "SHA-256:  $(cut -d' ' -f1 "$deb.sha256")"
fi

# ─── AppImage ───
# A continuous release can change under the same tag. Pin both the executable we run and the
# runtime it would otherwise download and embed in every user's AppImage.
appimage_asset() {
    local dest=$1 asset=$2 digest=$3 file=$1
    if [[ ! -f $dest ]]; then
        file=$(mktemp "$dest.XXXXXXXX")
        if ! curl -fsSL --retry 3 -H 'Accept: application/octet-stream' -o "$file" \
            "https://api.github.com/repos/AppImage/$asset"; then
            rm -f -- "$file"; return 1
        fi
    fi
    if ! printf '%s  %s\n' "$digest" "$file" | sha256sum --check; then
        [[ $file == "$dest" ]] || rm -f -- "$file"
        return 1
    fi
    [[ $file == "$dest" ]] || mv -- "$file" "$dest"
}

if command -v mksquashfs >/dev/null; then
    cache=${CARGO_TARGET_DIR:-$HOME/.cache}
    mkdir -p "$cache"
    tool="$cache/appimagetool-x86_64.AppImage"
    runtime="$cache/appimage-runtime-x86_64"
    appimage_asset "$tool" appimagetool/releases/assets/715388534 \
        e8c1169c4af66c3184d7ee110713d4be04befe671fa358e2c1591ee840553b03
    appimage_asset "$runtime" type2-runtime/releases/assets/657374641 \
        617aa77314d57c8b8e4fae9c3f0b35af7b30d5529cb69e98f64f92510ed98a46
    chmod +x "$tool"
    appdir="dist/AppDir"
    rm -rf "$appdir" && mkdir -p "$appdir/usr/lib" "$appdir/usr/share/applications" "$appdir/usr/share/icons/hicolor/32x32/apps" \
        "$appdir/usr/share/icons/hicolor/96x96/apps" "$appdir/usr/share/metainfo" "$appdir/bin"
    cp "$staging/bin/arke" "$appdir/bin/arke"
    mkdir -p "$appdir/usr/share/doc/arke"
    cp LICENSE THIRD_PARTY_{LICENSES,NOTICES}.md "$appdir/usr/share/doc/arke/"
    cp installer/linux/AppRun "$appdir/AppRun" && chmod +x "$appdir/AppRun"
    cp installer/linux/arke.desktop "$appdir/arke.desktop"
    cp crates/app/assets/brand/arke-96.png "$appdir/arke.png"
    cp installer/linux/arke.desktop "$appdir/usr/share/applications/"
    cp installer/linux/arke.appdata.xml "$appdir/usr/share/metainfo/arke.appdata.xml"
    sed -i "s/@@VERSION@@/$version/; s/@@DATE@@/$date/" "$appdir/usr/share/metainfo/arke.appdata.xml"
    cp crates/app/assets/brand/arke-32.png "$appdir/usr/share/icons/hicolor/32x32/apps/arke.png"
    cp crates/app/assets/brand/arke-96.png "$appdir/usr/share/icons/hicolor/96x96/apps/arke.png"
    # Bundle the baseline's client libraries together with their own redistribution notices.
    # A non-Debian local build uses the host's libraries, like the tarball.
    if command -v dpkg-query >/dev/null; then
        while IFS= read -r lib; do
            owner=$(dpkg-query -S -- "$(readlink -f "$lib")")
            package=${owner%%:*}
            install -Dm644 "/usr/share/doc/$package/copyright" "$appdir/usr/share/doc/$package/copyright"
            cp -L "$lib" "$appdir/usr/lib/"
        done < <(ldd "$staging/bin/arke" | awk '$3 ~ /\/lib(xkbcommon|xcb|bsd|md|Xau|Xdmcp)/ {print $3}')
    fi
    appimage="dist/arke-$version-$commit-x86_64.AppImage"
    ARCH=x86_64 "$tool" --appimage-extract-and-run --runtime-file "$runtime" --no-appstream "$appdir" "$appimage"
    (cd dist && sha256sum "$(basename "$appimage")" > "$(basename "$appimage").sha256")
    rm -rf "$appdir" squashfs-root
    echo "AppImage: $appimage ($(du -h "$appimage" | cut -f1))"
    echo "SHA-256:  $(cut -d' ' -f1 "$appimage.sha256")"
fi
