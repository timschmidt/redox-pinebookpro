#!/usr/bin/env bash
set -euo pipefail
root=$(cd "$(dirname "$0")/.." && pwd)
cd "$root/tests/boot-handoff-qemu"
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
export CARGO_TARGET_DIR="$root/.build/boot-handoff-qemu-target"
qemu=${QEMU_AARCH64:-qemu-system-aarch64}
if ! command -v "$qemu" >/dev/null && [[ -x "$root/.build/qemu-local/usr/bin/qemu-system-aarch64" ]]; then
    qemu="$root/.build/qemu-local/usr/bin/qemu-system-aarch64"
fi
mkdir -p "$root/.build/boot-handoff-qemu"
for caches in off on; do
    features=()
    if [[ $caches == on ]]; then features=(--features caches-on); fi
    "${cargo_cmd[@]}" rustc --locked --release --bin boot-handoff-qemu "${features[@]}" \
        --target "$root/sources/kernel/targets/aarch64-unknown-kernel.json" \
        -Zjson-target-spec -Zbuild-std=core -Zbuild-std-features=compiler-builtins-mem \
        "${extra_args[@]}" -- -C link-arg=-T -C "link-arg=$PWD/link.ld"
    for cpu in cortex-a53 cortex-a72 max; do
        for virtualization in off on; do
            log="$root/.build/boot-handoff-qemu/$cpu-el-$virtualization-caches-$caches.log"
            timeout 20s "$qemu" -machine "virt,gic-version=3,virtualization=$virtualization" \
                -cpu "$cpu" -smp 1 -m 256M -nographic -monitor none -nic none \
                -semihosting-config enable=on,target=native \
                -kernel "$CARGO_TARGET_DIR/aarch64-unknown-kernel/release/boot-handoff-qemu" | tee "$log"
            rg -q '^PASS production handoff:' "$log"
        done
    done
done
