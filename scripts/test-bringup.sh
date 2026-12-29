#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."
mkdir -p .build
rustc --edition=2024 --test tests/bringup.rs -o .build/bringup-tests
.build/bringup-tests "$@"
rustc --edition=2024 --test tests/aarch64_suspend.rs -o .build/aarch64-suspend-test
.build/aarch64-suspend-test "$@"
rustc --edition=2024 --test tests/slots.rs -o .build/slot-tests
.build/slot-tests "$@"
rustc --edition=2024 --test tests/storage.rs -o .build/storage-tests
.build/storage-tests "$@"
rustc --edition=2024 --test tools/pbp-report.rs -o .build/pbp-report-test
.build/pbp-report-test "$@"
