#!/usr/bin/env bash
# Builds a standalone catchzap.app for macOS (Apple Silicon + Intel) and zips it for copying elsewhere.
#
#   ./deploy_mac.sh                  universal app, runs on macOS 11 and later
#   ARCHS=aarch64 ./deploy_mac.sh    Apple Silicon only (builds twice as fast)
#
# Run it on a Mac with Rust (https://rustup.rs) and the Xcode command line tools (xcode-select --install).
# Output: dist/catchzap.app and dist/catchzap-<version>-macos.zip
#
# The app is signed ad hoc, not notarized: on another Mac, open it once with right-click > Open
# (on macOS 15+: System Settings > Privacy & Security > Open Anyway), or clear the download flag with
#   xattr -dr com.apple.quarantine catchzap.app
set -euo pipefail

cd "$(dirname "$0")"
if [[ $(uname -s) != Darwin ]]; then
    echo "deploy_mac.sh: run this on macOS." >&2
    exit 1
fi

NAME=catchzap
BUNDLE_ID=dev.catchzap.app
VERSION=$(sed -n 's/^version *= *"\(.*\)"/\1/p' Cargo.toml | head -1)
ARCHS=${ARCHS:-"aarch64 x86_64"}
export MACOSX_DEPLOYMENT_TARGET=${MACOSX_DEPLOYMENT_TARGET:-11.0}

binaries=()
for arch in $ARCHS; do
    target="$arch-apple-darwin"
    rustup target list --installed | grep -qx "$target" || rustup target add "$target"
    echo "==> building $target (macOS $MACOSX_DEPLOYMENT_TARGET+)"
    cargo build --release --target "$target"
    binaries+=("target/$target/release/$NAME")
done

app="dist/$NAME.app"
rm -rf "$app"
mkdir -p "$app/Contents/MacOS"

lipo -create "${binaries[@]}" -output "$app/Contents/MacOS/$NAME"
strip -x "$app/Contents/MacOS/$NAME"

cat > "$app/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>CFBundleExecutable</key>
    <string>$NAME</string>
    <key>CFBundleIdentifier</key>
    <string>$BUNDLE_ID</string>
    <key>CFBundleName</key>
    <string>$NAME</string>
    <key>CFBundleDisplayName</key>
    <string>$NAME</string>
    <key>CFBundlePackageType</key>
    <string>APPL</string>
    <key>CFBundleShortVersionString</key>
    <string>$VERSION</string>
    <key>CFBundleVersion</key>
    <string>$VERSION</string>
    <key>LSMinimumSystemVersion</key>
    <string>$MACOSX_DEPLOYMENT_TARGET</string>
    <key>NSHighResolutionCapable</key>
    <true/>
</dict>
</plist>
PLIST

# Ad-hoc signature: Apple Silicon refuses to run unsigned code, and the seal must cover the plist.
codesign --force --deep --sign - "$app"

zip="dist/$NAME-$VERSION-macos.zip"
rm -f "$zip"
# ditto keeps the bundle's permissions and signature intact.
ditto -c -k --keepParent "$app" "$zip"

echo
lipo -info "$app/Contents/MacOS/$NAME"
echo "==> $app"
echo "==> $zip"
