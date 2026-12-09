#!/usr/bin/env bash
set -euo pipefail
root=$(cd "$(dirname "$0")/.." && pwd)
cd "$root"
extra_args=()
if [[ -f "$root/.build/bootloader-offline.toml" ]]; then
    extra_args=(--offline --config "$root/.build/bootloader-offline.toml")
fi
export CARGO_TARGET_DIR="$root/.build/boot-handoff-test-target"
cargo test --locked --manifest-path tests/boot-handoff/Cargo.toml "${extra_args[@]}" "$@"
