#!/usr/bin/env bash
set -euo pipefail
root=$(cd "$(dirname "$0")/.." && pwd)
cd "$root"
extra_args=()
if [[ -f "$root/.build/offline.toml" ]]; then
    extra_args=(--offline --config "$root/.build/offline.toml")
fi
export CARGO_TARGET_DIR="$root/.build/dtb-test-target"
cargo test --locked --manifest-path tests/dtb/Cargo.toml "${extra_args[@]}" "$@"
