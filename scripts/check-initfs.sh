#!/bin/bash
# check-initfs.sh [TARGET]: fail if base's initfs carries a different redoxfs
# than the redoxfs recipe built.
#
# The root filesystem is served by the initfs copy of redoxfs, which base
# takes from its sysroot when it is cooked. The cookbook does not re-cook
# base when only a dependency changed, so after redoxfs is rebuilt (a new
# patch, say) the image can ship the new /usr/bin/redoxfs and an old
# initfs one. That happened on 2026-12-17: the root filesystem ran a
# redoxfs without the fmap-cache fix and served deleted files' pages as
# the contents of new ones. Fix: `make cr.base`.
set -eo pipefail
T=${1:-aarch64-unknown-redox}
# Prefer a generated checkout when invoked from its redox/ directory.
if [ -f recipes/core/base/recipe.toml ]; then
    R=$PWD
else
    R=$(cd "$(dirname "$0")/../redox" && pwd)
fi
initfs=$R/recipes/core/base/target/$T/build/initfs/bin/redoxfs
recipe=$R/recipes/core/redoxfs/target/$T/stage/usr/bin/redoxfs
for f in "$initfs" "$recipe"; do
    [ -f "$f" ] || { echo "check-initfs: missing $f" >&2; exit 1; }
done
a=$(sha256sum "$initfs" | cut -d" " -f1)
b=$(sha256sum "$recipe" | cut -d" " -f1)
if [ "$a" != "$b" ]; then
    echo "check-initfs: initfs redoxfs $a differs from the redoxfs recipe's $b; run 'make cr.base' and rebuild the image" >&2
    exit 1
fi
echo "check-initfs: initfs redoxfs matches the recipe ($a)"
