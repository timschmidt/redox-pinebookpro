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
exec python3 "$(dirname "$0")/image_packages.py" "$R" "$T"
