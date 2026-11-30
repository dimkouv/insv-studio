#!/bin/sh
# Installs or updates INSV Studio for the current user:
#
#   curl -fsSL https://raw.githubusercontent.com/dimkouv/insv-studio/main/install.sh | sh
#
# and removes it with `... | sh -s -- --uninstall`.
#
# On Linux, puts the AppImage of the latest release in ~/.local/bin/insv-studio
# (and `insv`, the command-line tool, next to it), then adds a launcher entry,
# the icon and the .insv file type. On macOS, puts INSV Studio.app in
# ~/Applications and the `insv-studio` and `insv` commands in ~/.local/bin.
# Nothing outside your home directory changes.
set -eu

REPO=dimkouv/insv-studio
URL=${INSV_STUDIO_RELEASE_URL:-https://github.com/$REPO/releases/latest/download}
APP_ID=io.github.dimkouv.InsvStudio
BIN=${XDG_BIN_HOME:-$HOME/.local/bin}
DATA=${XDG_DATA_HOME:-$HOME/.local/share}
APP=$BIN/insv-studio

die() {
    printf 'error: %s\n' "$*" >&2
    exit 1
}

# SHA-256 of a file (macOS has shasum; most Linux distributions sha256sum).
sha256() {
    if command -v sha256sum >/dev/null 2>&1; then sha256sum "$1"; else shasum -a 256 "$1"; fi | cut -d' ' -f1
}

# The latest release's checksum list, which also names its downloads.
fetch_sums() {
    curl -fsSL "$URL/SHA256SUMS" -o "$tmp/SHA256SUMS" || die "can't reach the latest release ($URL)"
}

# Installs a command in $BIN that runs `$1`.
command_wrapper() {
    cat >"$BIN/$2" <<EOF
#!/bin/sh
# $3
exec "$1" "\$@"
EOF
    chmod 755 "$BIN/$2"
}

path_note() {
    case ":$PATH:" in
    *":$BIN:"*) ;;
    *) echo "Note: $BIN isn't on your PATH, so the insv-studio and insv commands aren't found from a terminal." ;;
    esac
}

if [ "$(uname -s)" = Darwin ]; then
    APPS=${INSV_STUDIO_APPS:-$HOME/Applications}
    MAC_APP="$APPS/INSV Studio.app"
    if [ "${1:-}" = --uninstall ]; then
        rm -rf "$MAC_APP"
        rm -f "$BIN/insv-studio" "$BIN/insv"
        echo "INSV Studio is uninstalled. Your edits (the .segments files next to your recordings) are kept."
        exit 0
    fi
    for tool in curl ditto shasum; do
        command -v "$tool" >/dev/null 2>&1 || die "$tool is needed"
    done
    tmp=$(mktemp -d)
    trap 'rm -rf "$tmp"' EXIT
    trap 'exit 1' INT TERM

    fetch_sums
    name=$(awk '{ print $2 }' "$tmp/SHA256SUMS" | grep -E '^INSV_Studio-[0-9A-Za-z.+-]+-macos\.zip$' | head -n 1)
    [ -n "$name" ] || die "the latest release has no macOS app yet"
    version=${name#INSV_Studio-}
    version=${version%-macos.zip}
    sum=$(grep -E "^[0-9a-f]{64}  $name\$" "$tmp/SHA256SUMS" | cut -d' ' -f1)

    installed=$(defaults read "$MAC_APP/Contents/Info" CFBundleShortVersionString 2>/dev/null || true)
    if [ "$installed" = "$version" ]; then
        echo "INSV Studio $version is already installed and up to date."
    else
        echo "Downloading INSV Studio $version..."
        curl -fL --progress-bar "$URL/$name" -o "$tmp/app.zip"
        [ "$(sha256 "$tmp/app.zip")" = "$sum" ] || die "the download is damaged (checksum mismatch); please try again"
        ditto -x -k "$tmp/app.zip" "$tmp/app"
        [ -x "$tmp/app/INSV Studio.app/Contents/MacOS/insv-studio" ] || die "the download doesn't contain the app"
        mkdir -p "$APPS"
        # Unpack next to the destination first, so the switch is quick.
        rm -rf "$APPS/.INSV Studio.app.new"
        ditto "$tmp/app/INSV Studio.app" "$APPS/.INSV Studio.app.new"
        rm -rf "$MAC_APP"
        mv "$APPS/.INSV Studio.app.new" "$MAC_APP"
        # curl doesn't quarantine its downloads; make sure nothing else did.
        xattr -dr com.apple.quarantine "$MAC_APP" 2>/dev/null || true
    fi

    mkdir -p "$BIN"
    command_wrapper "$MAC_APP/Contents/MacOS/insv-studio" insv-studio "INSV Studio (see: insv-studio --help)."
    command_wrapper "$MAC_APP/Contents/MacOS/insv" insv "INSV Studio's command-line tool (see: insv --help)."

    echo "INSV Studio $version is installed in $APPS. Open it from Launchpad or Spotlight, or run: insv-studio [clip.insv]"
    path_note
    exit 0
fi

refresh() {
    update-mime-database "$DATA/mime" >/dev/null 2>&1 || true
    update-desktop-database "$DATA/applications" >/dev/null 2>&1 || true
    gtk-update-icon-cache -q -t "$DATA/icons/hicolor" >/dev/null 2>&1 || true
    if command -v kbuildsycoca6 >/dev/null 2>&1; then kbuildsycoca6 >/dev/null 2>&1 || true; fi
}

if [ "${1:-}" = --uninstall ]; then
    rm -f "$APP" "$BIN/insv" "$DATA/applications/$APP_ID.desktop" "$DATA/mime/packages/$APP_ID.xml" \
        "$DATA/icons/hicolor/512x512/apps/$APP_ID.png"
    refresh
    echo "INSV Studio is uninstalled. Your edits (the .segments files next to your recordings) are kept."
    exit 0
fi

[ "$(uname -s)" = Linux ] && [ "$(uname -m)" = x86_64 ] || die "INSV Studio is available for x86-64 Linux and macOS only."
for tool in curl sha256sum; do
    command -v "$tool" >/dev/null 2>&1 || die "$tool is needed"
done

tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
trap 'exit 1' INT TERM

# The release's checksum list names its AppImage.
fetch_sums
name=$(awk '{ print $2 }' "$tmp/SHA256SUMS" | grep -E '^INSV_Studio-[0-9A-Za-z.+-]+-x86_64\.AppImage$' | head -n 1)
[ -n "$name" ] || die "the latest release has no AppImage"
version=${name#INSV_Studio-}
version=${version%-x86_64.AppImage}
sum=$(grep -E "^[0-9a-f]{64}  $name\$" "$tmp/SHA256SUMS" | cut -d' ' -f1)

mkdir -p "$BIN"
if [ -f "$APP" ] && [ "$(sha256sum "$APP" | cut -d' ' -f1)" = "$sum" ]; then
    echo "INSV Studio $version is already installed and up to date."
else
    echo "Downloading INSV Studio $version..."
    curl -fL --progress-bar "$URL/$name" -o "$tmp/app"
    [ "$(sha256sum "$tmp/app" | cut -d' ' -f1)" = "$sum" ] || die "the download is damaged (checksum mismatch); please try again"
    chmod 755 "$tmp/app"
    # Copy next to the destination first, so the switch is a rename.
    cp "$tmp/app" "$APP.new"
    mv -f "$APP.new" "$APP"
fi

cat >"$BIN/insv" <<EOF
#!/bin/sh
# INSV Studio's command-line tool (see: insv --help).
exec "$APP" insv "\$@"
EOF
chmod 755 "$BIN/insv"

# Launcher entry, icon and file type, from the AppImage itself.
(
    cd "$tmp"
    for part in applications icons mime; do
        "$APP" --appimage-extract "usr/share/$part/*" >/dev/null
    done
)
share=$tmp/squashfs-root/usr/share
mkdir -p "$DATA/applications" "$DATA/mime/packages" "$DATA/icons/hicolor/512x512/apps"
sed "s|^Exec=.*|Exec=\"$APP\" %f|" "$share/applications/$APP_ID.desktop" >"$DATA/applications/$APP_ID.desktop"
cp "$share/mime/packages/$APP_ID.xml" "$DATA/mime/packages/$APP_ID.xml"
cp "$share/icons/hicolor/512x512/apps/$APP_ID.png" "$DATA/icons/hicolor/512x512/apps/$APP_ID.png"
refresh
xdg-mime default "$APP_ID.desktop" video/x-insta360-insv >/dev/null 2>&1 || true

echo "INSV Studio $version is installed. Start it from your app launcher, or run: insv-studio [clip.insv]"
path_note
if ! command -v fusermount3 >/dev/null 2>&1 && ! command -v fusermount >/dev/null 2>&1; then
    echo "Note: FUSE isn't installed (fuse3 package); if the app doesn't start, run it with --appimage-extract-and-run."
fi
if ! command -v vainfo >/dev/null 2>&1 || ! vainfo >/dev/null 2>&1; then
    echo "Note: no working VAAPI driver found (check with vainfo); video then decodes and encodes on the CPU, which is slower."
fi
