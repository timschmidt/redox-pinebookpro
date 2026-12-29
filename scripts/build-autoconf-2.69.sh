#!/usr/bin/env bash
# Host tool required by the GCC and GNU binutils recipes in the full image.
set -euo pipefail
source "$(dirname "$0")/host-archive.sh"
root=$(cd "${1:-$(dirname "$0")/..}" && pwd)
prefix="$root/.build/autoconf-2.69"
mkdir -p "$root/.build/bin"
cd "$root/.build"
archive=autoconf-2.69.tar.xz
fetch_host_archive "https://mirrors.kernel.org/gnu/autoconf/$archive" \
    64ebcec9f8ac5b2487125a86a7760d2591ac9e1d3dbd59489633f9de62a57684 \
    "https://ftpmirror.gnu.org/autoconf/$archive" "https://ftp.gnu.org/gnu/autoconf/$archive"
mkdir -p autoconf-src
tar -xf "$archive" -C autoconf-src --strip-components=1
cd autoconf-src
./configure --prefix="$prefix"
make
make install
ln -sfn "$prefix/bin/autoreconf" "$root/.build/bin/autoreconf2.69"
"$root/.build/bin/autoreconf2.69" --version
