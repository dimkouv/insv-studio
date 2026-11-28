#!/usr/bin/env bash
# Builds the INSV Studio AppImage. Runs as root inside Ubuntu 22.04
# (glibc 2.35): in CI the `ubuntu:22.04` container, locally via
# build-local.sh. The result runs on Ubuntu 22.04 / Debian 12 / Fedora 36
# and newer.
#
# Bundled: the app, FFmpeg (built here: VAAPI, x264, x265, SoX resampler)
# and the libraries it pulls in. Taken from the host on purpose: the GPU and
# audio stack (libva + its drivers, Vulkan, Mesa, ALSA/PipeWire, Wayland/X11,
# glibc), which must match the host's drivers and services.
set -euo pipefail

SRC=${SRC:-$(cd "$(dirname "$0")/../.." && pwd)}
CACHE=${CACHE:-/opt/insv-build}
OUT=${OUT:-$SRC/dist}
APP_ID=io.github.dimkouv.InsvStudio
# Everything downloaded is pinned and checked. FFmpeg's hash is that of the
# release tarball whose GPG signature (FFmpeg release key FCF9 86EA 15E6 E293
# A564 4F10 B432 2F04 D676 58D8) was verified when it was pinned.
FFMPEG_VERSION=9.1
FFMPEG_SHA256=1a4d394ae63d190a526cd052eb4415c156b5c5e2df37efab41a7de0b8fde2433
RUSTUP_VERSION=1.29.3
RUSTUP_SHA256=b1c8cb14e30889e7e2999e6b69e62d9e9b9ffc0f4df8180564d306d9680e6c55
RUST_VERSION=1.100.0
LINUXDEPLOY_VERSION=1-alpha-20251107-1
LINUXDEPLOY_SHA256=c20cd71e3a4e3b80c3483cef793cda3f4e990aca14014d23c544ca3ce1270b4d

# Downloads `url` to `file` and checks its SHA-256.
fetch() {
    local url=$1 file=$2 sha=$3
    if [ ! -f "$file" ] || ! echo "$sha  $file" | sha256sum -c --quiet - 2>/dev/null; then
        curl -sSfL "$url" -o "$file.download"
        echo "$sha  $file.download" | sha256sum -c --quiet - || { echo "checksum mismatch for $url" >&2; exit 1; }
        mv "$file.download" "$file"
    fi
}
export DEBIAN_FRONTEND=noninteractive
mkdir -p "$CACHE" "$OUT"

echo "==> build dependencies"
apt-get update -qq
apt-get install -y -qq --no-install-recommends \
    build-essential nasm pkg-config clang libclang-dev curl ca-certificates xz-utils file patchelf \
    libva-dev libdrm-dev libasound2-dev libx264-dev libx265-dev libnuma-dev libsoxr-dev desktop-file-utils appstream >/dev/null

FF="$CACHE/ffmpeg-$FFMPEG_VERSION"
if [ ! -f "$FF/lib/libavcodec.so" ]; then
    echo "==> FFmpeg $FFMPEG_VERSION"
    cd "$CACHE"
    fetch "https://ffmpeg.org/releases/ffmpeg-$FFMPEG_VERSION.tar.xz" ffmpeg.tar.xz "$FFMPEG_SHA256"
    rm -rf ffmpeg-src && mkdir ffmpeg-src && tar xf ffmpeg.tar.xz -C ffmpeg-src --strip-components=1 --no-same-owner
    cd ffmpeg-src
    ./configure --prefix="$FF" --enable-shared --disable-static \
        --disable-programs --disable-doc --disable-avdevice --disable-avfilter --disable-network \
        --enable-gpl --enable-libx264 --enable-libx265 --enable-libsoxr --enable-vaapi >/dev/null
    make -j"$(nproc)" >/dev/null
    make install >/dev/null
fi
export PKG_CONFIG_PATH="$FF/lib/pkgconfig"
export LD_LIBRARY_PATH="$FF/lib"

if [ ! -x "$HOME/.cargo/bin/rustup" ]; then
    fetch "https://static.rust-lang.org/rustup/archive/$RUSTUP_VERSION/x86_64-unknown-linux-gnu/rustup-init" "$CACHE/rustup-init" "$RUSTUP_SHA256"
    chmod +x "$CACHE/rustup-init"
    "$CACHE/rustup-init" -y --profile minimal --default-toolchain none >/dev/null
fi
. "$HOME/.cargo/env"
# The toolchain itself is checked by rustup against the signed release manifest.
rustup toolchain install "$RUST_VERSION" --profile minimal >/dev/null
export RUSTUP_TOOLCHAIN="$RUST_VERSION"

echo "==> INSV Studio${INSV_VERSION:+ $INSV_VERSION}"
cd "$SRC"
TARGET="$SRC/target/appimage"
cargo build --release --locked -p insv-viewer -p insv-cli --target-dir "$TARGET"
VERSION=$("$TARGET/release/insv-studio" --version | awk '{print $2}')

echo "==> AppDir"
APPDIR="$CACHE/AppDir"
rm -rf "$APPDIR"
install -Dm755 "$TARGET/release/insv-studio" "$APPDIR/usr/bin/insv-studio"
install -Dm755 "$TARGET/release/insv" "$APPDIR/usr/bin/insv"
# The AppStream release entry names the version being built.
mkdir -p "$APPDIR/usr/share/metainfo"
METAINFO="$APPDIR/usr/share/metainfo/$APP_ID.appdata.xml"
awk -v v="$VERSION" -v d="$(date -u +%F)" '
    /<releases>/ { print "  <releases>"; print "    <release version=\"" v "\" date=\"" d "\"/>"; print "  </releases>"; skip = 1; next }
    /<\/releases>/ { skip = 0; next }
    !skip' "packaging/linux/$APP_ID.metainfo.xml" >"$METAINFO"
install -Dm644 "packaging/linux/$APP_ID.mime.xml" "$APPDIR/usr/share/mime/packages/$APP_ID.xml"
install -Dm644 LICENSE "$APPDIR/usr/share/doc/insv-studio/LICENSE"
install -Dm644 packaging/appimage/THIRD_PARTY.md "$APPDIR/usr/share/doc/insv-studio/THIRD_PARTY.md"

TOOLS="$CACHE/tools"
mkdir -p "$TOOLS"
LINUXDEPLOY="$TOOLS/linuxdeploy-$LINUXDEPLOY_VERSION"
fetch "https://github.com/linuxdeploy/linuxdeploy/releases/download/$LINUXDEPLOY_VERSION/linuxdeploy-x86_64.AppImage" "$LINUXDEPLOY" "$LINUXDEPLOY_SHA256"
chmod +x "$LINUXDEPLOY"

# linuxdeploy wants the icon named after the app ID (as in the .desktop file).
ICON="$CACHE/$APP_ID.png"
cp assets/logo.png "$ICON"

echo "==> AppImage"
# Validate the AppStream metadata offline (appimagetool would also check that
# the project URLs are reachable, which fails for builds made before release).
appstreamcli validate --no-net "$METAINFO"
export NO_APPSTREAM=1
export APPIMAGE_EXTRACT_AND_RUN=1 NO_STRIP=1
export LDAI_OUTPUT="$OUT/INSV_Studio-$VERSION-x86_64.AppImage"
export LINUXDEPLOY_OUTPUT_VERSION="$VERSION"
# libva and libdrm must be the host's: libva only loads drivers built for its
# own version or older, and the drivers come from the host.
"$LINUXDEPLOY" --appdir "$APPDIR" \
    --executable "$APPDIR/usr/bin/insv-studio" --executable "$APPDIR/usr/bin/insv" \
    --desktop-file "packaging/linux/$APP_ID.desktop" \
    --icon-file "$ICON" \
    --custom-apprun packaging/appimage/AppRun \
    --exclude-library 'libva.so*' --exclude-library 'libva-drm.so*' --exclude-library 'libva-x11.so*' \
    --exclude-library 'libdrm.so*' --exclude-library 'libvulkan.so*' --exclude-library 'libasound.so*' \
    --output appimage
echo "==> $LDAI_OUTPUT"
ls -la "$LDAI_OUTPUT"
