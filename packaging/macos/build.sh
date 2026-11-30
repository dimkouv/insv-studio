#!/usr/bin/env bash
# Builds INSV Studio.app for macOS 11 and newer and zips it into dist/ as
# INSV_Studio-<version>-macos.zip. The app is universal (Apple silicon and
# Intel) and holds both programs: the editor (Contents/MacOS/insv-studio)
# and the command-line tool (Contents/MacOS/insv).
#
# Needs Rust with both macOS targets
# (rustup target add aarch64-apple-darwin x86_64-apple-darwin) and the Xcode
# command-line tools. Nothing else: on macOS the app uses the system's
# VideoToolbox, Metal and AudioToolbox, so no FFmpeg is built or bundled.
#
# The app is signed ad hoc, not with a Developer ID, and isn't notarized: a
# copy downloaded with a browser has to be allowed once in System Settings
# (see the README). install.sh downloads with curl, which needs no such step.
#
#   INSV_VERSION   version to stamp (default: the one in Cargo.toml)
#   TARGETS        Rust targets to build (default: both; one is enough for a quick local build)
set -euo pipefail

SRC=$(cd "$(dirname "$0")/../.." && pwd)
OUT=${OUT:-$SRC/dist}
TARGETS=${TARGETS:-aarch64-apple-darwin x86_64-apple-darwin}
export INSV_VERSION=${INSV_VERSION:-$(grep -m1 '^version = ' "$SRC/Cargo.toml" | cut -d'"' -f2)}
export MACOSX_DEPLOYMENT_TARGET=11.0
NAME="INSV Studio"
ZIP=$OUT/INSV_Studio-$INSV_VERSION-macos.zip

[ "$(uname -s)" = Darwin ] || { echo "build.sh builds the macOS app on macOS" >&2; exit 1; }
cd "$SRC"

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

echo "==> INSV Studio $INSV_VERSION for $TARGETS"
bins=()
for target in $TARGETS; do
    cargo build --release --locked --target "$target" -p insv-viewer -p insv-cli
    bins+=("target/$target/release")
done

app=$work/$NAME.app
mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources"
for bin in insv-studio insv; do
    lipo -create "${bins[@]/%//$bin}" -output "$app/Contents/MacOS/$bin"
done
sed "s/@VERSION@/$INSV_VERSION/g" packaging/macos/Info.plist >"$app/Contents/Info.plist"
plutil -lint -s "$app/Contents/Info.plist"

# The icon, at every size the Finder and the Dock ask for.
iconset=$work/AppIcon.iconset
mkdir -p "$iconset"
for size in 16 32 128 256 512; do
    sips -z "$size" "$size" assets/logo.png --out "$iconset/icon_${size}x${size}.png" >/dev/null
    [ "$size" = 512 ] || sips -z $((size * 2)) $((size * 2)) assets/logo.png --out "$iconset/icon_${size}x${size}@2x.png" >/dev/null
done
iconutil -c icns "$iconset" -o "$app/Contents/Resources/AppIcon.icns"

# Apple silicon only runs signed code; an ad-hoc signature is enough for that.
codesign --force --sign - "$app/Contents/MacOS/insv"
codesign --force --sign - "$app"
codesign --verify --strict "$app"

"$app/Contents/MacOS/insv-studio" --version | grep -qx "insv-studio $INSV_VERSION"
"$app/Contents/MacOS/insv" --version | grep -qx "insv $INSV_VERSION"

mkdir -p "$OUT"
rm -f "$ZIP"
# ditto keeps the bundle's symlinks, permissions and signature intact.
ditto -c -k --keepParent "$app" "$ZIP"
echo "==> $ZIP ($(du -h "$ZIP" | cut -f1); $(lipo -archs "$app/Contents/MacOS/insv-studio"))"
