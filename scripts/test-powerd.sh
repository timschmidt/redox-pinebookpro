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
