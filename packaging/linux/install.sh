#!/usr/bin/env bash
# Builds and installs INSV Studio for the current user from source: the
# `insv-studio` editor and the `insv` CLI into ~/.cargo/bin, plus a launcher
# entry, icon and the .insv file type so clips open from the file manager.
# (The AppImage from the releases page needs none of this.)
#
# Needs: Rust (rustup), clang, pkg-config and FFmpeg's development files
# (Arch: ffmpeg clang; Debian/Ubuntu: libavcodec-dev libavformat-dev
# libavutil-dev libswresample-dev libva-dev libasound2-dev clang pkg-config).
# For hardware decoding/encoding: a VAAPI driver (intel-media-driver or mesa).
set -euo pipefail
cd "$(dirname "$0")/../.."
id=io.github.dimkouv.InsvStudio

cargo install --locked --path crates/insv-viewer
cargo install --locked --path crates/insv-cli

data="${XDG_DATA_HOME:-$HOME/.local/share}"
install -Dm644 "packaging/linux/$id.desktop" "$data/applications/$id.desktop"
install -Dm644 "packaging/linux/$id.mime.xml" "$data/mime/packages/$id.xml"
install -Dm644 assets/logo.svg "$data/icons/hicolor/scalable/apps/$id.svg"
install -Dm644 assets/logo.png "$data/icons/hicolor/512x512/apps/$id.png"
update-mime-database "$data/mime" >/dev/null 2>&1 || true
update-desktop-database "$data/applications" >/dev/null 2>&1 || true
gtk-update-icon-cache -q "$data/icons/hicolor" >/dev/null 2>&1 || true
command -v kbuildsycoca6 >/dev/null && kbuildsycoca6 >/dev/null 2>&1 || true
xdg-mime default "$id.desktop" video/x-insta360-insv 2>/dev/null || true

echo "Installed. Open a clip with: insv-studio clip.insv (or double-click it / start INSV Studio from the launcher)."
if ! command -v vainfo >/dev/null || ! vainfo >/dev/null 2>&1; then
    echo "Note: no working VAAPI driver found; decoding and encoding will run on the CPU (slower)."
fi
