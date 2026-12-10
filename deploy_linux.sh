#!/usr/bin/env bash
# Builds a standalone catchzap binary for Linux and packs it for copying elsewhere.
#
#   ./deploy_linux.sh
#
# Run it on Linux (building under WSL2 also works): GPUI links the system's X11 and Wayland libraries,
# so it cannot be cross-built from macOS. It builds for the machine's own architecture (x86_64 or aarch64).
# Output: dist/catchzap and dist/catchzap-<version>-linux-<arch>.tar.gz
#
# To build, it needs Rust (https://rustup.rs) and these packages:
#   Debian/Ubuntu: sudo apt install build-essential pkg-config libxkbcommon-dev libxkbcommon-x11-dev libxcb1-dev libfreetype-dev
#   Fedora:        sudo dnf install gcc pkgconf-pkg-config libxkbcommon-devel libxkbcommon-x11-devel libxcb-devel freetype-devel
#   Arch:          sudo pacman -S --needed base-devel libxkbcommon libxkbcommon-x11 libxcb freetype2
#
# The machine that runs it needs a desktop session (X11 or Wayland), a Vulkan driver and at least one
# font; desktops have all three, minimal and WSL installs may not:
#   Debian/Ubuntu: sudo apt install libvulkan1 mesa-vulkan-drivers fonts-dejavu-core
#   Fedora:        sudo dnf install vulkan-loader mesa-vulkan-drivers dejavu-sans-mono-fonts
# The binary needs a glibc at least as new as the build machine's, so build on the oldest
# distribution you want it to run on.
set -euo pipefail

cd "$(dirname "$0")"
if [[ $(uname -s) != Linux ]]; then
    echo "deploy_linux.sh: run this on Linux; GPUI cannot be cross-built for Linux from $(uname -s)." >&2
    exit 1
fi

NAME=catchzap
VERSION=$(sed -n 's/^version *= *"\(.*\)"/\1/p' Cargo.toml | head -1)
ARCH=$(uname -m)

if ! command -v cargo >/dev/null; then
    echo "deploy_linux.sh: cargo not found; install Rust from https://rustup.rs" >&2
    exit 1
fi
# Fail early, with the package list, instead of deep in the link step.
if command -v pkg-config >/dev/null; then
    missing=()
    for lib in xkbcommon xkbcommon-x11 xcb; do
        pkg-config --exists "$lib" || missing+=("$lib")
    done
    if ((${#missing[@]})); then
        echo "deploy_linux.sh: missing development libraries: ${missing[*]}" >&2
        echo "  see the package list at the top of this script" >&2
        exit 1
    fi
else
    echo "deploy_linux.sh: pkg-config not found; skipping the library check" >&2
fi

echo "==> building $NAME $VERSION for linux-$ARCH"
cargo build --release

mkdir -p dist
cp "target/release/$NAME" "dist/$NAME"
strip "dist/$NAME"

tarball="dist/$NAME-$VERSION-linux-$ARCH.tar.gz"
tar -C dist -czf "$tarball" "$NAME"

glibc=$(objdump -T "dist/$NAME" 2>/dev/null | grep -o 'GLIBC_[0-9.]*' | sort -uV | tail -1 || true)
echo
echo "==> dist/$NAME${glibc:+ (needs ${glibc/_/ } or newer)}"
echo "==> $tarball"
