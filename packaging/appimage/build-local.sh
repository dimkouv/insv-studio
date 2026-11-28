#!/usr/bin/env bash
# Builds the AppImage on any Linux host without root or containers: runs
# build.sh inside an Ubuntu 22.04 root in a rootless bubblewrap sandbox.
# Needs bwrap and unprivileged user namespaces. Output: dist/.
set -euo pipefail
SRC=$(cd "$(dirname "$0")/../.." && pwd)
BASE=${XDG_CACHE_HOME:-$HOME/.cache}/insv-studio-build
ROOT="$BASE/ubuntu-22.04"
TARBALL=ubuntu-base-22.04.5-base-amd64.tar.gz
SHA256=242cd8898b33ea806ef5f13b1076ed7c76f9f989d18384452f7166692438ff1a

if [ ! -x "$ROOT/bin/bash" ]; then
    mkdir -p "$BASE"
    curl -sSfL "https://cdimage.ubuntu.com/ubuntu-base/releases/22.04/release/$TARBALL" -o "$BASE/$TARBALL"
    echo "$SHA256  $BASE/$TARBALL" | sha256sum -c -
    mkdir -p "$ROOT"
    tar xzf "$BASE/$TARBALL" -C "$ROOT" --exclude='./dev/*'
    # apt drops privileges to _apt, which doesn't exist in a one-uid namespace.
    echo 'APT::Sandbox::User "root";' > "$ROOT/etc/apt/apt.conf.d/99rootless"
fi
mkdir -p "$ROOT/src" "$ROOT/opt/insv-build"
exec bwrap \
    --unshare-user --uid 0 --gid 0 --unshare-ipc --unshare-pid --die-with-parent \
    --bind "$ROOT" / --proc /proc --dev /dev --tmpfs /tmp \
    --ro-bind /etc/resolv.conf /etc/resolv.conf \
    --bind "$SRC" /src \
    --setenv HOME /root --setenv SRC /src --setenv CACHE /opt/insv-build --setenv OUT /src/dist \
    --setenv PATH /root/.cargo/bin:/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin \
    /bin/bash /src/packaging/appimage/build.sh
