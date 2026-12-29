#!/usr/bin/env bash
# Run cargo for aarch64-unknown-redox with the Redox prefix toolchain.
# Example: scripts/redox-cargo.sh build --release -p bcm2835-sdhcid   (run inside base/)
root=$(cd "$(dirname "$0")/.." && pwd)
sysroot="$root/redox/prefix/aarch64-unknown-redox/sysroot"
export PATH="$sysroot/bin:$PATH"
export CARGO_TARGET_AARCH64_UNKNOWN_REDOX_LINKER=aarch64-unknown-redox-gcc
# Match Cookbook: libgcc_eh's AArch64 atomics live in libgcc.
export CARGO_TARGET_AARCH64_UNKNOWN_REDOX_RUSTFLAGS+=" -Clink-arg=-lgcc"
export CC_aarch64_unknown_redox=aarch64-unknown-redox-gcc
export AR_aarch64_unknown_redox=aarch64-unknown-redox-ar
export RUSTUP_TOOLCHAIN="$sysroot"
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$root/.build/redox-cargo-target}"
exec "$sysroot/bin/cargo" "$@" --target aarch64-unknown-redox
