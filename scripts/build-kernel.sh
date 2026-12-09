#!/usr/bin/env bash
set -euo pipefail
root=$(cd "$(dirname "$0")/.." && pwd)
cd "$root/kernel"

if [[ -x "$root/.build/toolchain/bin/cargo" ]]; then
    cargo_cmd=("$root/.build/toolchain/bin/cargo")
    export RUSTC="$root/.build/toolchain/bin/rustc"
else
    cargo_cmd=(rustup run nightly-2026-05-24 cargo)
fi
extra_args=()
if [[ -f "$root/.build/offline.toml" ]]; then
    extra_args=(--offline --config "$root/.build/offline.toml")
fi
export CARGO_TARGET_DIR="$root/.build/kernel-target"
export COOKBOOK_SOURCE_IDENT="${COOKBOOK_SOURCE_IDENT:-pinebookpro-$(git describe --always --dirty)}"
mkdir -p "$root/.build/kernel"
features=()
if [[ -n "${KERNEL_FEATURES:-}" ]]; then
    features=(--features "$KERNEL_FEATURES")
fi
"${cargo_cmd[@]}" rustc --locked --release --bin kernel "${features[@]}" \
    --target "$root/kernel/targets/aarch64-unknown-kernel.json" \
    -Zjson-target-spec -Zbuild-std=core,alloc \
    -Zbuild-std-features=compiler-builtins-mem "${extra_args[@]}" -- \
    -C link-arg=-T -C "link-arg=$root/kernel/linkers/aarch64.ld" \
    -C link-arg=-z -C link-arg=max-page-size=0x1000 \
    --emit "link=$root/.build/kernel/kernel.all"
"${OBJCOPY:-llvm-objcopy}" --only-keep-debug \
    "$root/.build/kernel/kernel.all" "$root/.build/kernel/kernel.sym"
"${OBJCOPY:-llvm-objcopy}" --strip-debug \
    "$root/.build/kernel/kernel.all" "$root/.build/kernel/kernel"
