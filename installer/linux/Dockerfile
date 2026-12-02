# Arke's Linux build environment: Ubuntu 22.04, whose C library (glibc 2.35) is the oldest the
# binary is made to run on. `installer/linux/build.sh` builds in it by default:
#
#   installer/linux/build.sh
#
# The native libraries are those GPUI needs at build time (X11 and Wayland through xkbcommon,
# fontconfig, FreeType); nothing of them is linked into `arke` but what a desktop already has
# (see the README the tarball carries).
FROM ubuntu:22.04

ENV DEBIAN_FRONTEND=noninteractive
RUN apt-get update && apt-get install -y --no-install-recommends \
        build-essential curl ca-certificates file pkg-config git binutils squashfs-tools \
        libxkbcommon-dev libxkbcommon-x11-dev libwayland-dev libfontconfig1-dev \
        libfreetype6-dev libx11-xcb-dev libxext-dev libx11-dev libgl1-mesa-dev \
        libegl-mesa0 libvulkan-dev \
    && rm -rf /var/lib/apt/lists/*

# Pinned as rust-toolchain.toml pins it, with the lints and the formatter of that release.
ARG RUST=1.100.0
RUN curl -sSf https://sh.rustup.rs | sh -s -- -y --profile default \
        --default-toolchain "$RUST" --target x86_64-unknown-linux-gnu
ENV PATH=/root/.cargo/bin:$PATH

WORKDIR /src
