#!/usr/bin/env bash
# Builds a standalone catchzap.exe for Windows: copy that one file to run it elsewhere.
#
#   ./deploy_win.sh                  x86_64 (64-bit Intel/AMD)
#   ARCH=aarch64 ./deploy_win.sh     Windows on ARM; also needs LLVM's clang on PATH
#
# Run it on Windows in Git Bash (part of Git for Windows): GPUI compiles its DirectX shaders with
# fxc.exe from the Windows SDK, so it cannot be cross-built from macOS or Linux.
# Output: dist/catchzap.exe
#
# To build, it needs:
#   - Rust via rustup (https://rustup.rs), with the default MSVC toolchain
#   - Visual Studio Build Tools with "Desktop development with C++", which brings the Windows SDK
#     (and fxc.exe). If fxc.exe is somewhere unusual, set GPUI_FXC_PATH to it.
#
# The exe links the C runtime statically, so the machine that runs it needs nothing installed
# (Windows 10 or later).
set -euo pipefail

cd "$(dirname "$0")"
case $(uname -s) in
    MINGW* | MSYS* | CYGWIN*) ;;
    *)
        echo "deploy_win.sh: run this on Windows in Git Bash; GPUI's Windows build needs fxc.exe from the Windows SDK." >&2
        exit 1
        ;;
esac

NAME=catchzap
VERSION=$(sed -n 's/^version *= *"\(.*\)"/\1/p' Cargo.toml | head -1)
ARCH=${ARCH:-x86_64}
target="$ARCH-pc-windows-msvc"

if ! command -v cargo >/dev/null; then
    echo "deploy_win.sh: cargo not found; install Rust from https://rustup.rs" >&2
    exit 1
fi
rustup target list --installed | grep -qx "$target" || rustup target add "$target"

# GPUI looks for fxc.exe in GPUI_FXC_PATH, on PATH, then in one fixed SDK version; find the newest SDK's.
if [[ -z ${GPUI_FXC_PATH:-} ]] && ! command -v fxc.exe >/dev/null; then
    kits="$(cygpath -u "$(printenv 'ProgramFiles(x86)' || echo 'C:\Program Files (x86)')")/Windows Kits/10/bin"
    fxc=$(ls -d "$kits"/10.*/x64/fxc.exe 2>/dev/null | sort -V | tail -1 || true)
    if [[ -z $fxc ]]; then
        echo "deploy_win.sh: fxc.exe not found under $kits" >&2
        echo "  install Visual Studio Build Tools with 'Desktop development with C++', or set GPUI_FXC_PATH" >&2
        exit 1
    fi
    GPUI_FXC_PATH=$(cygpath -w "$fxc")
    export GPUI_FXC_PATH
fi

# Static C runtime: no Visual C++ Redistributable needed where the exe runs.
rustflags_var="CARGO_TARGET_$(echo "$target" | tr 'a-z-' 'A-Z_')_RUSTFLAGS"
export "$rustflags_var=-C target-feature=+crt-static"

echo "==> building $NAME $VERSION for $target"
cargo build --release --target "$target"

mkdir -p dist
cp "target/$target/release/$NAME.exe" "dist/$NAME.exe"

echo
echo "==> dist/$NAME.exe"
