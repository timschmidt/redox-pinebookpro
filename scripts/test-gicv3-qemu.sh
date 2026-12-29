#!/usr/bin/env bash
set -euo pipefail
root=$(cd "$(dirname "$0")/.." && pwd)
cd "$root/tests/gicv3-qemu"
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
export CARGO_TARGET_DIR="$root/.build/gicv3-qemu-target"
"${cargo_cmd[@]}" rustc --release --bin gicv3-qemu \
    --target "$root/sources/kernel/targets/aarch64-unknown-kernel.json" \
    -Zjson-target-spec -Zbuild-std=core -Zbuild-std-features=compiler-builtins-mem \
    "${extra_args[@]}" -- -C link-arg=-T -C "link-arg=$PWD/link.ld"
qemu=${QEMU_AARCH64:-qemu-system-aarch64}
if ! command -v "$qemu" >/dev/null && [[ -x "$root/.build/qemu-local/usr/bin/qemu-system-aarch64" ]]; then
    qemu="$root/.build/qemu-local/usr/bin/qemu-system-aarch64"
fi
mkdir -p "$root/.build/gicv3-qemu"
for virtualization in off on; do
    log="$root/.build/gicv3-qemu/el-$virtualization.log"
    timeout 20s "$qemu" -machine "virt,gic-version=3,virtualization=$virtualization" \
        -cpu cortex-a53 -smp 6 -m 256M -nographic -monitor none -nic none \
        -semihosting-config enable=on,target=native \
        -kernel "$CARGO_TARGET_DIR/aarch64-unknown-kernel/release/gicv3-qemu" | tee "$log"
    rg -q '^PASS gicv3 hardware smoke' "$log"
done
