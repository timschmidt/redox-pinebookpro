#!/usr/bin/env bash
# The driver's register tests run on the host, without a Redox sysroot.
set -euo pipefail
cd "$(dirname "$0")/.."
mkdir -p .build
for test in i2c wake typec battery cpufreq; do
    src="tests/rk3399_${test}.rs"
    if [[ $test == typec || $test == cpufreq ]]; then
        src="sources/base/drivers/power/rk3399-powerd/tests/$test.rs"
    fi
    rustc --edition=2021 --test "$src" -o ".build/test-${test}"
    ".build/test-${test}" "$@"
done

# The launcher's power-scheme consumer has no Orbital dependencies.
# Extract its new Rust module without fetching the rest of Orbutils.
scratch=$(mktemp -d)
trap 'rm -rf -- "$scratch"' EXIT
git -C "$scratch" apply --include=launcher/src/battery.rs \
    "$PWD/sources/redox/recipes/gui/orbutils/battery.patch"
rustc --edition=2021 --test "$scratch/launcher/src/battery.rs" -o "$scratch/launcher-battery"
"$scratch/launcher-battery" "$@"
