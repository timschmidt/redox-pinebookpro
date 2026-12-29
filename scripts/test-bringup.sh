#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."
mkdir -p .build
rustc --edition=2024 --test tests/bringup.rs -o .build/bringup-tests
.build/bringup-tests "$@"
rustc --edition=2024 --test tests/slots.rs -o .build/slot-tests
.build/slot-tests "$@"
