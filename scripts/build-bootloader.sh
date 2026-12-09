#!/usr/bin/env bash
set -euo pipefail
root=$(cd "$(dirname "$0")/.." && pwd)
cd "$root/bootloader"
if [[ -x "$root/.build/toolchain/bin/cargo" ]]; then
    cargo_cmd=("$root/.build/toolchain/bin/cargo")
    export RUSTC="$root/.build/toolchain/bin/rustc"
else
    cargo_cmd=(rustup run nightly-2026-05-24 cargo)
fi
extra_args=()
if [[ -f "$root/.build/bootloader-offline.toml" ]]; then
    extra_args=(--offline --config "$root/.build/bootloader-offline.toml")
fi
export CARGO_TARGET_DIR="$root/.build/bootloader-target"
export RUSTFLAGS='--cfg aes_force_soft -Zunstable-options'
mkdir -p "$root/.build/bootloader"
"${cargo_cmd[@]}" rustc --locked --release --bin bootloader --features live \
    --target aarch64-unknown-uefi -Zbuild-std=core,alloc \
    -Zbuild-std-features=compiler-builtins-mem "${extra_args[@]}" -- \
    --emit "link=$root/.build/bootloader/bootloader-live.efi"
