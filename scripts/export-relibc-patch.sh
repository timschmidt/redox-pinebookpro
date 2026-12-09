#!/usr/bin/env bash
set -euo pipefail
root=$(cd "$(dirname "$0")/.." && pwd)
cd "$root/.build/relibc"
[[ $(git rev-parse HEAD) == 08c786e109aeb1d8eb9e8901957cf64942cd9f59 ]] || {
    echo "relibc revision differs from the pinned recipe" >&2
    exit 1
}
git diff --binary HEAD -- redox-rt/src/arch/aarch64.rs src/ld_so/dso.rs > \
    "$root/redox/recipes/core/relibc/aarch64-signal-registers.patch"
