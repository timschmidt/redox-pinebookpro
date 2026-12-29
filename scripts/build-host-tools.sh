#!/usr/bin/env bash
# Host-only dependencies used by the full profile. Install inside the checkout.
set -euo pipefail
scripts=$(cd "$(dirname "$0")" && pwd)
root=$(cd "${1:-$scripts/..}" && pwd)
prefix="$root/.build"
mkdir -p "$prefix/bin"
if [[ ! -x "$prefix/bin/autoreconf2.69" ]]; then
    "$scripts/build-autoconf-2.69.sh" "$root"
fi

fetch_archive() {
    local url=$1 digest=$2 archive=${1##*/}
    if [[ ! -f $archive ]]; then
        curl -fsSL --retry 3 "$url" -o "$archive.partial"
        echo "$digest  $archive.partial" | sha256sum -c -
        mv "$archive.partial" "$archive"
    fi
    echo "$digest  $archive" | sha256sum -c -
}

cd "$prefix"
fetch_archive https://www.x.org/releases/individual/util/util-macros-1.20.2.tar.xz \
    9ac269eba24f672d7d7b3574e4be5f333d13f04a7712303b1821b2a51ac82e8e
tar -xf util-macros-1.20.2.tar.xz
cd util-macros-1.20.2
./configure --prefix="$prefix"
make install
test -s "$prefix/share/aclocal/xorg-macros.m4"

# libX11, libICE and others run autoreconf during source preparation,
# before the target's xtrans dependency is available in their sysroots.
cd "$prefix"
fetch_archive https://xorg.freedesktop.org/archive/individual/lib/xtrans-1.6.0.tar.xz \
    faafea166bf2451a173d9d593352940ec6404145c5d1da5c213423ce4d359e92
tar -xOf xtrans-1.6.0.tar.xz xtrans-1.6.0/xtrans.m4 >share/aclocal/xtrans.m4
test -s share/aclocal/xtrans.m4

# libfontenc requires XORG_FONT_MACROS_VERSION while running aclocal.
# The matching target font-util package is built in a separate sysroot.
fetch_archive https://www.x.org/releases/individual/font/font-util-1.4.1.tar.xz \
    5c9f64123c194b150fee89049991687386e6ff36ef2af7b80ba53efaf368cc95
(
    work=$(mktemp -d "$prefix/font-util.XXXXXXXX")
    trap 'rm -rf -- "$work"' EXIT
    tar -xf font-util-1.4.1.tar.xz -C "$work"
    cd "$work/font-util-1.4.1"
    ./configure --prefix="$prefix"
    install -m 644 fontutil.m4 "$prefix/share/aclocal/"
)
test -s share/aclocal/fontutil.m4

# The Orbital video driver regenerates configure with Redox libtool.
# Keep the X server's extension checks available to that host aclocal.
fetch_archive https://www.x.org/releases/individual/xserver/xorg-server-21.1.16.tar.xz \
    b14a116d2d805debc5b5b2aac505a279e69b217dae2fae2dfcb62400471a9970
tar -xOf xorg-server-21.1.16.tar.xz xorg-server-21.1.16/xorg-server.m4 >share/aclocal/xorg-server.m4
grep -Fq 'AC_DEFUN([XORG_DRIVER_CHECK_EXT]' share/aclocal/xorg-server.m4
printf 'Host tools ready in %s\n' "$prefix"
