#!/usr/bin/env bash
# Repack the cookbook-built initfs with extra/updated files for an ESP override.
#   mk-initfs.sh OUT [bin/NAME=LOCAL | lib/drivers/NAME=LOCAL | lib/init.d/NAME=LOCAL ...]
# Output OUT can be installed with: pbp-esp-install.py OUT:redox/initfs
set -euo pipefail
root=$(cd "$(dirname "$0")/.." && pwd)
build="$root/redox/recipes/core/base/target/aarch64-unknown-redox/build"
out=$1; shift
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
cp -a "$build/initfs" "$tmp/initfs"
for spec in "$@"; do
    dst=${spec%%=*}; src=${spec#*=}
    mkdir -p "$tmp/initfs/$(dirname "$dst")"
    cp "$src" "$tmp/initfs/$dst"
done
bootstrap=$(find "$build" -path "*release/bootstrap" -type f | head -1)
cargo run -q --release --manifest-path "$root/base/initfs/tools/Cargo.toml" --bin redox-initfs-ar -- \
    "$tmp/initfs" "$bootstrap" -o "$out"
ls -la "$out"
