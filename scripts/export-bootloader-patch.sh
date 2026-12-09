#!/usr/bin/env bash
set -euo pipefail
root=$(cd "$(dirname "$0")/.." && pwd)
cd "$root/bootloader"
[[ $(git rev-parse HEAD) == f3d9261b5fc81418c259c5059f46ee7087e86ed8 ]] || {
    echo "Bootloader revision differs from the pinned recipe" >&2
    exit 1
}
patch="$root/redox/recipes/core/bootloader/pinebookpro.patch"
git diff --binary HEAD -- src > "$patch"
while IFS= read -r -d '' file; do
    result=0
    git diff --no-index --binary -- /dev/null "$file" >> "$patch" || result=$?
    [[ $result -le 1 ]] || exit "$result"
done < <(git ls-files --others --exclude-standard -z -- src)
