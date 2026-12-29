#!/usr/bin/env bash
# The driver's register tests run on the host, without a Redox sysroot.
set -euo pipefail
cd "$(dirname "$0")/.."
mkdir -p .build
for test in i2c wake typec battery; do
    rustc --edition=2021 --test "tests/rk3399_${test}.rs" -o ".build/test-${test}"
    ".build/test-${test}" "$@"
done
